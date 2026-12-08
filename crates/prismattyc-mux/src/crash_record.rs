//! What the supervisor knows about the last unexpected pmuxd exit.
//!
//! The login supervisor writes `<socket>.crash.json` when the daemon it
//! watches dies without an orderly stop. The relaunched daemon adds how many
//! sessions it restored. `pmux up`, `pmux restart` and the app read the
//! record to say why the server went away. Every read is bounded, so a huge
//! log or record never stalls the caller.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Quick crashes in a row before the supervisor stops restarting.
pub const CRASH_LIMIT: u32 = 5;
/// A daemon that ran this long before it died resets the crash count.
pub const QUICK_CRASH: Duration = Duration::from_secs(60);
/// The first restart delay; each quick crash doubles it up to [`MAX_DELAY`].
pub const FIRST_DELAY: Duration = Duration::from_secs(1);
pub const MAX_DELAY: Duration = Duration::from_secs(30);
/// Log lines kept in the record and printed by the CLI.
pub const TAIL_LINES: usize = 8;
const TAIL_BYTES: u64 = 64 * 1024;
const RECORD_BYTES: u64 = 64 * 1024;
const CAUSE_CHARS: usize = 120;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrashRecord {
    /// Unix seconds when the daemon was found dead.
    pub at: u64,
    /// A short reason, such as "too many open files" or "killed by SIGKILL".
    pub cause: String,
    /// The last log lines the daemon wrote before it died.
    #[serde(default)]
    pub log_tail: Vec<String>,
    /// Quick crashes in a row, this one included.
    pub crashes: u32,
    /// The supervisor stopped restarting after [`CRASH_LIMIT`] quick crashes.
    #[serde(default)]
    pub gave_up: bool,
    /// Unix seconds when the relaunched daemon finished restoring.
    #[serde(default)]
    pub restarted_at: Option<u64>,
    /// Sessions the relaunched daemon restored.
    #[serde(default)]
    pub restored: Option<usize>,
    /// The daemon that went away was one the supervisor adopted, not one it
    /// started, so the start that `pmux up` waits for has not failed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub adopted: bool,
    /// The `pmux up` start attempts waiting when the supervisor started this
    /// daemon or began to watch it. Callers that overlap join the same start.
    /// Empty in records written before attempts were named.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attempts: Vec<String>,
}

pub fn path(socket: &Path) -> PathBuf {
    socket.with_extension("crash.json")
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// The record, or `None` when it is absent, too large or unreadable.
pub fn load(socket: &Path) -> Option<CrashRecord> {
    let file = std::fs::File::open(path(socket)).ok()?;
    let mut raw = Vec::new();
    file.take(RECORD_BYTES + 1).read_to_end(&mut raw).ok()?;
    if raw.len() as u64 > RECORD_BYTES {
        return None;
    }
    serde_json::from_slice(&raw).ok()
}

/// Replace the record. A reader sees the old or the new one, never a torn file.
/// It is written under the start attempts' lock, so a `pmux up` retiring the
/// record it read never removes a newer one written meanwhile.
pub fn save(socket: &Path, record: &CrashRecord) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(record)?;
    with_attempts(socket, || replace(&path(socket), &bytes))
}

fn replace(target: &Path, bytes: &[u8]) -> Result<()> {
    let temporary = target.with_extension(format!("tmp-{}", std::process::id()));
    // A write that fails part way leaves the target as it was.
    let published = crate::private_fs::write(&temporary, bytes)
        .and_then(|()| std::fs::rename(&temporary, target));
    if let Err(error) = published {
        let _ = std::fs::remove_file(&temporary);
        return Err(error.into());
    }
    Ok(())
}

/// Where each waiting `pmux up` publishes the name of its start attempt.
pub fn attempt_path(socket: &Path) -> PathBuf {
    socket.with_extension("start-attempt")
}

/// The lock held while the start attempts or the crash record change. It is
/// a file of its own: the attempts are replaced whole, so a lock on them
/// would go with the old file.
fn attempts_lock_path(socket: &Path) -> PathBuf {
    socket.with_extension("start-attempt.lock")
}

/// The most start attempts that may wait at once. A caller past it is
/// refused rather than dropping one that still waits.
const ATTEMPTS_KEPT: usize = 32;

/// A `pmux up` start attempt, published while it waits. Every daemon the
/// supervisor starts, or begins to watch, while it is published carries its
/// name in the crash record, together with any other attempt waiting then.
/// A daemon from before it does not, even when it dies in the same second.
/// Dropping it withdraws the name.
pub struct Attempt {
    socket: PathBuf,
    id: String,
}

impl Attempt {
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Withdraw this attempt after it reported `record`. The last attempt
    /// the record names to do so removes it, so the next start does not
    /// report it again. Overlapping callers withdraw one at a time under the
    /// lock [`save`] also takes, so exactly one of them is last, and it
    /// removes only the record it read, never a newer one. When the attempts
    /// cannot be read or written, the record stays: another caller may still
    /// need it.
    pub fn withdraw_reported(&self, record: &CrashRecord) {
        let _ = with_attempts(&self.socket, || {
            let mut attempts = read_attempts(&self.socket)?;
            // Without this attempt's own name the file was lost or replaced,
            // so it cannot tell who else still waits.
            anyhow::ensure!(
                attempts.contains(&self.id),
                "the start attempts no longer name this one"
            );
            attempts.retain(|attempt| *attempt != self.id);
            let another_waits = attempts
                .iter()
                .any(|waiting| record.attempts.contains(waiting));
            // Withdraw first: the record goes only once that is published.
            publish_attempts(&self.socket, &attempts)?;
            if !another_waits && load(&self.socket).as_ref() == Some(record) {
                std::fs::remove_file(path(&self.socket))?;
            }
            Ok(())
        });
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        let _ = edit_attempts(&self.socket, |attempts| {
            attempts.retain(|attempt| *attempt != self.id);
            Ok(())
        });
    }
}

/// Name a new start attempt and publish it next to the attempts still
/// waiting. Refused while [`ATTEMPTS_KEPT`] others wait.
pub fn begin_attempt(socket: &Path) -> Result<Attempt> {
    static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    let sequence = SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let id = format!("{}-{nanos}-{sequence}", std::process::id());
    if let Some(dir) = socket.parent() {
        crate::private_fs::create_dir(dir)?;
    }
    edit_attempts(socket, |attempts| {
        anyhow::ensure!(
            attempts.len() < ATTEMPTS_KEPT,
            "{} other pmux up calls already wait for this server to start; try again when they finish",
            attempts.len()
        );
        attempts.push(id.clone());
        Ok(())
    })?;
    Ok(Attempt {
        socket: socket.to_path_buf(),
        id,
    })
}

/// The start attempts waiting now.
pub fn current_attempts(socket: &Path) -> Vec<String> {
    // They are replaced whole, so a reader sees the old list or the new one.
    read_attempts(socket).unwrap_or_default()
}

/// Run `work` holding the start attempts' exclusive lock.
fn with_attempts<T>(socket: &Path, work: impl FnOnce() -> Result<T>) -> Result<T> {
    let lock = crate::private_fs::open(
        &attempts_lock_path(socket),
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true),
    )?;
    lock.lock()?;
    work()
}

/// Change the published attempts under an exclusive lock, so overlapping
/// callers each keep theirs. Nothing is written when `change` fails. A file
/// that cannot be read counts as empty: it names no attempt that could be
/// kept.
fn edit_attempts<T>(
    socket: &Path,
    change: impl FnOnce(&mut Vec<String>) -> Result<T>,
) -> Result<T> {
    with_attempts(socket, || {
        let mut attempts = read_attempts(socket).unwrap_or_default();
        let result = change(&mut attempts)?;
        publish_attempts(socket, &attempts)?;
        Ok(result)
    })
}

/// Replace the published attempts whole. A write that fails part way leaves
/// the previous list as it was.
fn publish_attempts(socket: &Path, attempts: &[String]) -> Result<()> {
    let mut text = attempts.join("\n");
    if !text.is_empty() {
        text.push('\n');
    }
    replace(&attempt_path(socket), text.as_bytes())
}

/// The attempts in the file whose `pmux up` still runs: one that was killed
/// while it waited never withdrew its name. No file names none; a file that
/// cannot be read whole as text is an error.
fn read_attempts(socket: &Path) -> Result<Vec<String>> {
    const LIMIT: u64 = 64 * ATTEMPTS_KEPT as u64 * 2;
    let file = match std::fs::File::open(attempt_path(socket)) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut raw = String::new();
    file.take(LIMIT + 1).read_to_string(&mut raw)?;
    anyhow::ensure!(
        raw.len() as u64 <= LIMIT,
        "the start attempts file is too large"
    );
    Ok(raw
        .lines()
        .map(str::trim)
        .filter(|attempt| {
            attempt
                .split('-')
                .next()
                .and_then(|pid| pid.parse::<u32>().ok())
                .is_some_and(|pid| pid == std::process::id() || crate::procinfo::pid_alive(pid))
        })
        .map(str::to_string)
        .collect())
}

/// Called by a daemon that has just restored the workspace: a crash the
/// supervisor recorded and has not yet seen answered gets the restore count.
pub fn mark_restored(socket: &Path, restored: usize) -> Result<()> {
    let Some(mut record) = load(socket) else {
        return Ok(());
    };
    if record.restarted_at.is_some() || record.gave_up {
        return Ok(());
    }
    record.restarted_at = Some(unix_now());
    record.restored = Some(restored);
    save(socket, &record)
}

/// The length of the log now, so a later tail shows only what came after.
pub fn log_len(log: &Path) -> u64 {
    std::fs::metadata(log).map_or(0, |meta| meta.len())
}

/// The last `lines` non-empty lines written to `log` at or after byte
/// `from`, reading at most the final 64 KiB.
pub fn log_tail(log: &Path, from: u64, lines: usize) -> Vec<String> {
    let Ok(mut file) = std::fs::File::open(log) else {
        return Vec::new();
    };
    let len = file.metadata().map_or(0, |meta| meta.len());
    // A rotated or truncated log starts again at zero.
    let from = if from > len { 0 } else { from };
    let start = from.max(len.saturating_sub(TAIL_BYTES));
    if file.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut raw = Vec::new();
    if file.take(TAIL_BYTES).read_to_end(&mut raw).is_err() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&raw);
    let mut all: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    // A read that started mid-line drops the partial first line.
    if start > from && !all.is_empty() {
        all.remove(0);
    }
    let first = all.len().saturating_sub(lines);
    all[first..].iter().map(|line| line.to_string()).collect()
}

/// How a supervised daemon ended, as far as its supervisor can tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    /// The supervisor's own child exited with this code.
    Code(i32),
    /// The supervisor's own child was killed by this signal.
    Signal(i32),
    /// A daemon the supervisor adopted stopped answering.
    Vanished,
}

impl Ending {
    pub fn from_status(status: std::process::ExitStatus) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            if let Some(signal) = status.signal() {
                return Self::Signal(signal);
            }
        }
        Self::Code(status.code().unwrap_or(-1))
    }
}

/// A short cause from the daemon's last log lines, else from how it ended.
pub fn cause(ending: Ending, tail: &[String]) -> String {
    for line in tail.iter().rev() {
        let lower = line.to_ascii_lowercase();
        if lower.contains("too many open files") || lower.contains("os error 24") {
            return "too many open files".into();
        }
        if lower.contains("no space left on device") || lower.contains("os error 28") {
            return "no space left on device".into();
        }
        if lower.contains("cannot allocate memory") || lower.contains("memory allocation of") {
            return "out of memory".into();
        }
    }
    // A Rust panic prints "panicked at <place>:" and the message on the next
    // line; `main` returning an error prints "Error: <message>".
    for (index, line) in tail.iter().enumerate().rev() {
        if line.contains("panicked at") {
            let message = tail
                .get(index + 1)
                .filter(|next| !next.starts_with("note:"))
                .map_or(line.as_str(), String::as_str);
            return clip(&format!("panic: {}", message.trim()));
        }
        if let Some(message) = line.strip_prefix("Error: ") {
            return clip(message.trim());
        }
    }
    match ending {
        Ending::Signal(signal) => format!("killed by {}", signal_name(signal)),
        Ending::Code(code) => format!("exit code {code}"),
        Ending::Vanished => "stopped unexpectedly".into(),
    }
}

fn clip(text: &str) -> String {
    if text.chars().count() <= CAUSE_CHARS {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(CAUSE_CHARS - 1).collect();
    clipped.push('…');
    clipped
}

fn signal_name(signal: i32) -> String {
    let name = match signal {
        1 => "SIGHUP",
        2 => "SIGINT",
        3 => "SIGQUIT",
        4 => "SIGILL",
        6 => "SIGABRT",
        9 => "SIGKILL",
        11 => "SIGSEGV",
        13 => "SIGPIPE",
        15 => "SIGTERM",
        #[cfg(target_os = "linux")]
        7 => "SIGBUS",
        #[cfg(not(target_os = "linux"))]
        10 => "SIGBUS",
        _ => return format!("signal {signal}"),
    };
    name.to_string()
}

/// The supervisor's restart pacing: a delay that doubles with each quick
/// crash, and a stop after [`CRASH_LIMIT`] of them in a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Backoff {
    pub crashes: u32,
    pub delay: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Self {
            crashes: 0,
            delay: FIRST_DELAY,
        }
    }
}

/// What the supervisor does after a crash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    RestartAfter(Duration),
    GiveUp,
}

impl Backoff {
    /// Count a crash of a daemon that ran for `uptime`.
    pub fn crashed(&mut self, uptime: Duration) -> Next {
        if uptime >= QUICK_CRASH {
            *self = Self::default();
        }
        self.crashes += 1;
        if self.crashes >= CRASH_LIMIT {
            return Next::GiveUp;
        }
        let delay = self.delay;
        self.delay = (self.delay * 2).min(MAX_DELAY);
        Next::RestartAfter(delay)
    }
}

/// `H:MM` in the local time zone, for "restarted after a crash at 6:06".
pub fn local_clock(unix: u64) -> String {
    let minutes = local_minutes_of_day(unix);
    format!("{}:{:02}", minutes / 60, minutes % 60)
}

#[cfg(unix)]
fn local_minutes_of_day(unix: u64) -> u64 {
    let Ok(time) = libc::time_t::try_from(unix) else {
        return utc_minutes_of_day(unix);
    };
    // SAFETY: localtime_r writes only into the zeroed `tm` we pass and reads
    // the time value we own; both outlive the call.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&time, &mut tm) }.is_null() {
        return utc_minutes_of_day(unix);
    }
    u64::try_from(tm.tm_hour * 60 + tm.tm_min).unwrap_or(0)
}

#[cfg(windows)]
fn local_minutes_of_day(unix: u64) -> u64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
    // FILETIME counts 100 ns ticks since 1601-01-01.
    const EPOCH_GAP: u64 = 11_644_473_600;
    let ticks = (unix + EPOCH_GAP) * 10_000_000;
    let utc = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut local = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    // SAFETY: both pointers name live stack values for the whole call.
    if unsafe { FileTimeToLocalFileTime(&utc, &mut local) } == 0 {
        return utc_minutes_of_day(unix);
    }
    let local_ticks = (u64::from(local.dwHighDateTime) << 32) | u64::from(local.dwLowDateTime);
    (local_ticks / 10_000_000 / 60) % (24 * 60)
}

#[cfg(not(any(unix, windows)))]
fn local_minutes_of_day(unix: u64) -> u64 {
    utc_minutes_of_day(unix)
}

fn utc_minutes_of_day(unix: u64) -> u64 {
    (unix / 60) % (24 * 60)
}

/// Whether `record` means the start attempt `attempt` has failed: an
/// unanswered crash of a daemon the supervisor started, or began to watch,
/// during that attempt. A record about an older daemon names an older attempt
/// or none, even when it was written after this attempt began. A daemon
/// adopted on its way out (one still going away, as after a failed live
/// update) does not end the start unless the supervisor gave up: it starts a
/// new one.
pub fn ends_the_start(record: &CrashRecord, attempt: &str) -> bool {
    record.restarted_at.is_none()
        && record.attempts.iter().any(|named| named == attempt)
        && (!record.adopted || record.gave_up)
}

/// The app's one-line notice for a crash the daemon came back from.
pub fn restart_notice(record: &CrashRecord) -> Option<String> {
    let restored = record.restored?;
    record.restarted_at?;
    let sessions = if restored == 1 { "session" } else { "sessions" };
    Some(format!(
        "Server restarted after a crash at {} ({}); {restored} {sessions} restored",
        local_clock(record.at),
        record.cause
    ))
}

/// The CLI's account of a crash the daemon did not come back from.
pub fn stopped_report(record: &CrashRecord) -> String {
    let mut report = if record.gave_up {
        format!(
            "pmuxd crashed {} times in a row and was not restarted; last crash at {}: {}",
            record.crashes,
            local_clock(record.at),
            record.cause
        )
    } else {
        format!(
            "pmuxd stopped unexpectedly at {}: {}",
            local_clock(record.at),
            record.cause
        )
    };
    if !record.log_tail.is_empty() {
        report.push_str("\nlast log lines:");
        for line in &record.log_tail {
            report.push_str("\n  ");
            report.push_str(line);
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pmux-crash-record-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn lines(text: &[&str]) -> Vec<String> {
        text.iter().map(|line| line.to_string()).collect()
    }

    #[test]
    fn emfile_in_the_log_names_the_cause_over_the_signal() {
        let tail = lines(&[
            "accept failed",
            "Error: accept control connection: Too many open files (os error 24)",
        ]);
        assert_eq!(cause(Ending::Code(1), &tail), "too many open files");
    }

    #[test]
    fn a_panic_names_its_message() {
        let tail = lines(&[
            "thread 'main' panicked at crates/x/src/lib.rs:10:5:",
            "index out of bounds: the len is 0 but the index is 3",
            "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace",
        ]);
        assert_eq!(
            cause(Ending::Signal(6), &tail),
            "panic: index out of bounds: the len is 0 but the index is 3"
        );
    }

    #[test]
    fn a_main_error_names_its_message() {
        let tail = lines(&["starting", "Error: bind control socket: Address in use"]);
        assert_eq!(
            cause(Ending::Code(1), &tail),
            "bind control socket: Address in use"
        );
    }

    #[test]
    fn without_log_evidence_the_ending_is_the_cause() {
        assert_eq!(cause(Ending::Signal(9), &[]), "killed by SIGKILL");
        assert_eq!(cause(Ending::Code(3), &lines(&["ok"])), "exit code 3");
        assert_eq!(cause(Ending::Vanished, &[]), "stopped unexpectedly");
    }

    #[test]
    fn long_causes_are_clipped() {
        let long = format!("Error: {}", "x".repeat(400));
        let found = cause(Ending::Code(1), &[long]);
        assert_eq!(found.chars().count(), CAUSE_CHARS);
        assert!(found.ends_with('…'));
    }

    #[test]
    fn quick_crashes_back_off_then_give_up() {
        let mut backoff = Backoff::default();
        let quick = Duration::from_secs(2);
        let mut delays = Vec::new();
        while let Next::RestartAfter(delay) = backoff.crashed(quick) {
            delays.push(delay.as_secs());
        }
        assert_eq!(delays, [1, 2, 4, 8]);
        assert_eq!(backoff.crashes, CRASH_LIMIT);
    }

    #[test]
    fn the_delay_is_capped() {
        let mut backoff = Backoff {
            crashes: 0,
            delay: Duration::from_secs(16),
        };
        assert_eq!(
            backoff.crashed(Duration::ZERO),
            Next::RestartAfter(Duration::from_secs(16))
        );
        assert_eq!(
            backoff.crashed(Duration::ZERO),
            Next::RestartAfter(Duration::from_secs(30))
        );
        assert_eq!(
            backoff.crashed(Duration::ZERO),
            Next::RestartAfter(Duration::from_secs(30))
        );
    }

    #[test]
    fn a_long_run_resets_the_count() {
        let mut backoff = Backoff::default();
        for _ in 0..CRASH_LIMIT - 1 {
            assert!(matches!(
                backoff.crashed(Duration::from_secs(1)),
                Next::RestartAfter(_)
            ));
        }
        assert_eq!(
            backoff.crashed(QUICK_CRASH),
            Next::RestartAfter(FIRST_DELAY)
        );
        assert_eq!(backoff.crashes, 1);
    }

    #[test]
    fn the_tail_reads_only_what_came_after_the_mark_and_only_the_end() {
        let dir = scratch("tail");
        let log = dir.join("pmux.log");
        std::fs::write(&log, "old 1\nold 2\n").unwrap();
        let mark = log_len(&log);
        let mut body = String::new();
        for index in 0..20_000 {
            body.push_str(&format!("line {index}\n"));
        }
        std::fs::write(&log, format!("old 1\nold 2\n{body}")).unwrap();
        let tail = log_tail(&log, mark, 3);
        assert_eq!(tail, ["line 19997", "line 19998", "line 19999"]);
        std::fs::write(&log, "old 1\nold 2\nnew\n").unwrap();
        assert_eq!(log_tail(&log, mark, 5), ["new"]);
        // A log shorter than the mark was truncated: read it from the start.
        std::fs::write(&log, "fresh\n").unwrap();
        assert_eq!(log_tail(&log, mark, 5), ["fresh"]);
    }

    #[test]
    fn mark_restored_answers_an_open_crash_once() {
        let dir = scratch("answer");
        let socket = dir.join("pmux.sock");
        mark_restored(&socket, 4).unwrap();
        assert_eq!(load(&socket), None, "no crash, nothing to answer");
        let crash = CrashRecord {
            at: 100,
            cause: "killed by SIGKILL".into(),
            crashes: 1,
            ..CrashRecord::default()
        };
        save(&socket, &crash).unwrap();
        mark_restored(&socket, 4).unwrap();
        let answered = load(&socket).unwrap();
        assert_eq!(answered.restored, Some(4));
        let first = answered.restarted_at.unwrap();
        mark_restored(&socket, 9).unwrap();
        let again = load(&socket).unwrap();
        assert_eq!((again.restored, again.restarted_at), (Some(4), Some(first)));
    }

    #[test]
    fn a_gave_up_record_is_not_answered() {
        let dir = scratch("gave-up");
        let socket = dir.join("pmux.sock");
        let crash = CrashRecord {
            at: 100,
            cause: "too many open files".into(),
            crashes: CRASH_LIMIT,
            gave_up: true,
            ..CrashRecord::default()
        };
        save(&socket, &crash).unwrap();
        mark_restored(&socket, 4).unwrap();
        assert_eq!(load(&socket).unwrap(), crash);
    }

    #[test]
    fn only_a_crash_of_the_started_daemon_ends_the_start() {
        let started = CrashRecord {
            at: 100,
            cause: "too many open files".into(),
            crashes: 1,
            attempts: vec!["7-100-0".into()],
            ..CrashRecord::default()
        };
        assert!(ends_the_start(&started, "7-100-0"));
        assert!(!ends_the_start(&started, "8-100-0"), "another attempt");
        let unnamed = CrashRecord {
            attempts: Vec::new(),
            ..started.clone()
        };
        assert!(!ends_the_start(&unnamed, "7-100-0"), "from before attempts");
        let answered = CrashRecord {
            restarted_at: Some(101),
            ..started.clone()
        };
        assert!(!ends_the_start(&answered, "7-100-0"), "already restarted");
        // A daemon adopted on the way out (after a failed live update) went
        // away; the supervisor starts a new one, so the start goes on.
        let adopted = CrashRecord {
            cause: "stopped unexpectedly".into(),
            adopted: true,
            ..started.clone()
        };
        assert!(!ends_the_start(&adopted, "7-100-0"));
        let gave_up = CrashRecord {
            gave_up: true,
            ..adopted
        };
        assert!(
            ends_the_start(&gave_up, "7-100-0"),
            "a supervisor that gave up ends it"
        );
    }

    /// A daemon started just before `pmux up` began, and killed in the same
    /// second after it, is not the daemon that start is waiting for.
    #[test]
    fn a_daemon_from_an_earlier_attempt_does_not_end_this_start() {
        let dir = scratch("attempt");
        // `pmux up` names its attempt before anything made the socket's
        // directory.
        let socket = dir.join("run").join("pmux.sock");
        assert!(current_attempts(&socket).is_empty());
        let earlier = begin_attempt(&socket).unwrap();
        // The supervisor starts a daemon for that earlier attempt.
        let earlier_daemon = current_attempts(&socket);
        let ours = begin_attempt(&socket).unwrap();
        // The earlier daemon dies now, after this start began.
        let late = CrashRecord {
            at: unix_now(),
            cause: "killed by SIGKILL".into(),
            crashes: 1,
            attempts: earlier_daemon,
            ..CrashRecord::default()
        };
        save(&socket, &late).unwrap();
        assert!(
            !ends_the_start(&load(&socket).unwrap(), ours.id()),
            "a record about an earlier daemon ended this start"
        );
        // The daemon the supervisor starts now is this start's.
        let ours_died = CrashRecord {
            attempts: current_attempts(&socket),
            ..late
        };
        save(&socket, &ours_died).unwrap();
        assert!(ends_the_start(&load(&socket).unwrap(), ours.id()));
        drop((earlier, ours));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Two `pmux up` calls that both begin before the supervisor starts a
    /// daemon wait for that one daemon: its crash ends both starts, the first
    /// to report it leaves it for the other, and the last one retires it.
    #[test]
    fn overlapping_starts_both_see_the_crash_of_the_daemon_they_wait_for() {
        let dir = scratch("overlap");
        let socket = dir.join("pmux.sock");
        // A `pmux up` killed while it waited never withdrew its name.
        std::fs::write(attempt_path(&socket), "2000000000-1-0\n").unwrap();
        let first = begin_attempt(&socket).unwrap();
        let second = begin_attempt(&socket).unwrap();
        // The supervisor reads the attempts before it starts the daemon.
        let waiting = current_attempts(&socket);
        assert_eq!(waiting, [first.id(), second.id()]);
        let later = begin_attempt(&socket).unwrap();
        let crash = CrashRecord {
            at: unix_now(),
            cause: "too many open files".into(),
            crashes: 1,
            attempts: waiting,
            ..CrashRecord::default()
        };
        save(&socket, &crash).unwrap();
        let record = load(&socket).unwrap();
        assert!(ends_the_start(&record, first.id()), "the first caller");
        assert!(ends_the_start(&record, second.id()), "the second caller");
        assert!(
            !ends_the_start(&record, later.id()),
            "began after the spawn"
        );
        // `later` still waits, but for a daemon the record is not about.
        first.withdraw_reported(&record);
        assert_eq!(current_attempts(&socket), [second.id(), later.id()]);
        assert_eq!(
            load(&socket),
            Some(record.clone()),
            "the second caller still waits"
        );
        second.withdraw_reported(&record);
        assert_eq!(current_attempts(&socket), [later.id()]);
        assert_eq!(load(&socket), None, "the last caller to read it retires it");
        // A caller that returns withdraws its name.
        drop((first, second));
        assert_eq!(current_attempts(&socket), [later.id()]);
        drop(later);
        assert!(current_attempts(&socket).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The last caller to read a report leaves a newer one, written after it
    /// read, for the start that report is about.
    #[test]
    fn the_last_reader_keeps_a_newer_record() {
        let dir = scratch("newer");
        let socket = dir.join("pmux.sock");
        let first = begin_attempt(&socket).unwrap();
        let second = begin_attempt(&socket).unwrap();
        let reported = CrashRecord {
            at: unix_now(),
            cause: "too many open files".into(),
            crashes: 1,
            attempts: current_attempts(&socket),
            ..CrashRecord::default()
        };
        save(&socket, &reported).unwrap();
        first.withdraw_reported(&reported);
        // The supervisor records the next start's crash before the second
        // caller gets to retire the first one.
        let next = begin_attempt(&socket).unwrap();
        let newer = CrashRecord {
            crashes: 2,
            attempts: current_attempts(&socket),
            ..reported.clone()
        };
        save(&socket, &newer).unwrap();
        second.withdraw_reported(&reported);
        assert_eq!(load(&socket), Some(newer.clone()));
        assert!(ends_the_start(&newer, next.id()));
        drop((first, second, next));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A withdrawal whose list fails to write part way leaves the previous
    /// list whole, so the next caller still sees the third one waiting. The
    /// failing write runs in a child test process, since a file size limit
    /// applies to the whole process.
    #[cfg(unix)]
    #[test]
    fn a_withdrawal_that_fails_part_way_keeps_the_whole_list() {
        let dir = scratch("partial");
        let socket = dir.join("pmux.sock");
        let second = begin_attempt(&socket).unwrap();
        let third = begin_attempt(&socket).unwrap();
        let status = prismattyc_process::status(
            std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "crash_record::tests::withdraw_under_a_file_size_limit",
                    "--ignored",
                    "--nocapture",
                ])
                .env("PMUX_TEST_WITHDRAW_SOCKET", &socket)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null()),
        )
        .unwrap();
        assert!(status.success(), "{status}");
        let record = load(&socket).expect("the failed withdrawal kept the record");
        assert_eq!(record.attempts.len(), 3, "{record:?}");
        second.withdraw_reported(&record);
        assert_eq!(
            load(&socket),
            Some(record.clone()),
            "the third caller still waits"
        );
        third.withdraw_reported(&record);
        assert_eq!(load(&socket), None, "the last caller retires it");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Run by [`a_withdrawal_that_fails_part_way_keeps_the_whole_list`]: join
    /// its two attempts, record their crash, and withdraw with room left in
    /// a file for one name only.
    #[cfg(unix)]
    #[test]
    #[ignore = "run by a_withdrawal_that_fails_part_way_keeps_the_whole_list"]
    fn withdraw_under_a_file_size_limit() {
        let Some(socket) = std::env::var_os("PMUX_TEST_WITHDRAW_SOCKET") else {
            return;
        };
        let socket = PathBuf::from(socket);
        let first = begin_attempt(&socket).unwrap();
        let record = CrashRecord {
            at: unix_now(),
            cause: "too many open files".into(),
            crashes: 1,
            attempts: current_attempts(&socket),
            ..CrashRecord::default()
        };
        assert_eq!(record.attempts.len(), 3, "{record:?}");
        save(&socket, &record).unwrap();
        let one_name = record.attempts.iter().map(String::len).max().unwrap() + 1;
        // SAFETY: plain libc calls on this process. Only the soft limit
        // drops; the inherited hard limit stays, whatever it is. A write past
        // the soft limit then fails with EFBIG instead of raising SIGXFSZ.
        unsafe {
            let mut limit = std::mem::zeroed::<libc::rlimit>();
            assert_eq!(libc::getrlimit(libc::RLIMIT_FSIZE, &mut limit), 0);
            limit.rlim_cur = (one_name as libc::rlim_t).min(limit.rlim_max);
            libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
            assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &limit), 0);
        }
        first.withdraw_reported(&record);
        assert_eq!(load(&socket), Some(record), "another caller still waits");
    }

    /// When the waiting attempts cannot be read or written, a caller cannot
    /// tell whether another one still waits, so it leaves the record: for a
    /// file that cannot be opened, one that is gone, one that is not text,
    /// and one that no longer names the caller.
    #[test]
    fn a_caller_that_cannot_update_the_attempts_leaves_the_record() {
        type Break = fn(&Path);
        let breaks: [(&str, Break); 4] = [
            ("not-a-file", |file| {
                std::fs::remove_file(file).unwrap();
                std::fs::create_dir(file).unwrap();
            }),
            ("gone", |file| std::fs::remove_file(file).unwrap()),
            ("not-text", |file| {
                std::fs::write(file, b"\xff\xfe\n").unwrap()
            }),
            ("replaced", |file| {
                std::fs::write(file, format!("{}-1-0\n", std::process::id())).unwrap();
            }),
        ];
        for (case, break_file) in breaks {
            let dir = scratch(&format!("unusable-{case}"));
            let socket = dir.join("pmux.sock");
            let first = begin_attempt(&socket).unwrap();
            let second = begin_attempt(&socket).unwrap();
            let record = CrashRecord {
                at: unix_now(),
                cause: "too many open files".into(),
                crashes: 1,
                attempts: current_attempts(&socket),
                ..CrashRecord::default()
            };
            save(&socket, &record).unwrap();
            break_file(&attempt_path(&socket));
            first.withdraw_reported(&record);
            assert_eq!(
                load(&socket),
                Some(record),
                "{case}: the second caller may still need it"
            );
            drop((first, second));
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// Past the limit a new caller is refused, and every caller already
    /// waiting, the oldest included, still sees the crash it waits for.
    #[test]
    fn a_caller_past_the_limit_is_refused_and_every_waiting_caller_keeps_its_place() {
        let dir = scratch("limit");
        let socket = dir.join("pmux.sock");
        let waiting: Vec<Attempt> = (0..ATTEMPTS_KEPT)
            .map(|_| begin_attempt(&socket).unwrap())
            .collect();
        let error = begin_attempt(&socket).err().expect("one caller too many");
        assert!(
            error
                .to_string()
                .contains("32 other pmux up calls already wait"),
            "{error:#}"
        );
        let crash = CrashRecord {
            at: unix_now(),
            cause: "too many open files".into(),
            crashes: 1,
            attempts: current_attempts(&socket),
            ..CrashRecord::default()
        };
        for attempt in &waiting {
            assert!(ends_the_start(&crash, attempt.id()), "{}", attempt.id());
        }
        // A place frees up when a caller returns.
        drop(waiting);
        let next = begin_attempt(&socket).unwrap();
        assert_eq!(current_attempts(&socket), [next.id()]);
        drop(next);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_notice_names_the_cause_and_the_count() {
        let record = CrashRecord {
            at: 0,
            cause: "too many open files".into(),
            crashes: 1,
            restarted_at: Some(5),
            restored: Some(126),
            ..CrashRecord::default()
        };
        let notice = restart_notice(&record).unwrap();
        assert!(
            notice.starts_with("Server restarted after a crash at "),
            "{notice}"
        );
        assert!(
            notice.ends_with(" (too many open files); 126 sessions restored"),
            "{notice}"
        );
        let one = CrashRecord {
            restored: Some(1),
            ..record.clone()
        };
        assert!(restart_notice(&one)
            .unwrap()
            .ends_with("; 1 session restored"));
        let open = CrashRecord {
            restarted_at: None,
            restored: None,
            ..record
        };
        assert_eq!(restart_notice(&open), None);
    }

    #[test]
    fn the_stopped_report_lists_the_log_lines() {
        let record = CrashRecord {
            at: 0,
            cause: "too many open files".into(),
            log_tail: lines(&["a", "Error: accept: Too many open files (os error 24)"]),
            crashes: CRASH_LIMIT,
            gave_up: true,
            ..CrashRecord::default()
        };
        let report = stopped_report(&record);
        assert!(report
            .starts_with("pmuxd crashed 5 times in a row and was not restarted; last crash at "));
        assert!(report.contains(": too many open files\nlast log lines:\n  a\n  Error: accept"));
    }

    #[test]
    fn the_local_clock_is_hours_and_minutes() {
        let clock = local_clock(unix_now());
        let (hours, minutes) = clock.split_once(':').unwrap();
        assert!(hours.parse::<u32>().unwrap() < 24, "{clock}");
        assert_eq!(minutes.len(), 2, "{clock}");
        assert!(minutes.parse::<u32>().unwrap() < 60, "{clock}");
    }
}
