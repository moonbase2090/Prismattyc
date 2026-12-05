//! Open-file budget for the installed daemon.
//!
//! Login services set the limit. This module does not call `setrlimit`. It
//! counts open files when the daemon starts, when a client connects or
//! leaves, when a pane is created or removed, and when `pmux status` asks.
//! It warns once at 80 percent of the soft limit and publishes the count
//! beside the socket. A key delivered to a pane does not count.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

pub const WANTED_NOFILE: u64 = 8192;

// Keep the ordering of published snapshots identical to their sampling order.
static DAEMON_NOTE: std::sync::Mutex<FdNote> = std::sync::Mutex::new(FdNote::new());

/// Once-only warning latch. Tests use their own instance.
pub struct FdNote {
    warned: AtomicBool,
}

impl Default for FdNote {
    fn default() -> Self {
        Self::new()
    }
}

impl FdNote {
    pub const fn new() -> Self {
        Self {
            warned: AtomicBool::new(false),
        }
    }

    /// `Some` the first time `used` reaches 80 percent of `limit`.
    pub fn observe(&self, used: u64, limit: u64) -> Option<String> {
        if limit == 0 || u128::from(used) * 5 < u128::from(limit) * 4 {
            return None;
        }
        if self.warned.swap(true, Ordering::Relaxed) {
            return None;
        }
        Some(format!("pmuxd: open files are at {used} of {limit}"))
    }
}

/// Limit written into a login service: 8192, or the hard limit when that is lower.
pub fn service_nofile_limit() -> u64 {
    #[cfg(unix)]
    {
        if let Some(limits) = rlimit_nofile() {
            if let Some(hard) = finite_rlim(limits.rlim_max) {
                if hard < WANTED_NOFILE {
                    return hard;
                }
            }
        }
    }
    WANTED_NOFILE
}

/// `{socket}.sock` becomes `{socket}.fd-budget` in the same directory.
pub fn budget_path(socket: &Path) -> PathBuf {
    socket.with_extension("fd-budget")
}

/// `fds:    USED/LIMIT` from a budget file, or `None` when the text is not two tokens.
pub fn format_status(contents: &str) -> Option<String> {
    let mut parts = contents.split_whitespace();
    let used = parts.next()?;
    let limit = parts.next()?;
    if parts.next().is_some() || !used.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    if limit == "unlimited" {
        return Some(format!("fds:    {used}/unlimited"));
    }
    if !limit.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(format!("fds:    {used}/{limit}"))
}

/// Count, publish, and maybe warn. Write errors are ignored so pane creation still succeeds.
pub fn note(socket: &Path) {
    let budget = DAEMON_NOTE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    note_with(socket, &budget);
}

fn note_with(socket: &Path, budget: &FdNote) {
    let Some(used) = open_file_count() else {
        return;
    };
    let body = match soft_limit() {
        SoftLimit::Limited(limit) => {
            if let Some(line) = budget.observe(used, limit) {
                eprintln!("{line}");
            }
            format!("{used} {limit}\n")
        }
        #[cfg(unix)]
        SoftLimit::Unlimited => format!("{used} unlimited\n"),
        #[cfg(unix)]
        SoftLimit::Unknown => return,
    };
    let path = budget_path(socket);
    let staged = path.with_extension("fd-budget.tmp");
    if crate::private_fs::write(&staged, body.as_bytes())
        .and_then(|()| std::fs::rename(&staged, &path))
        .is_err()
    {
        let _ = std::fs::remove_file(staged);
    }
}

enum SoftLimit {
    Limited(u64),
    #[cfg(unix)]
    Unlimited,
    #[cfg(unix)]
    Unknown,
}

fn soft_limit() -> SoftLimit {
    #[cfg(unix)]
    {
        let Some(limits) = rlimit_nofile() else {
            return SoftLimit::Unknown;
        };
        match finite_rlim(limits.rlim_cur) {
            Some(limit) => SoftLimit::Limited(limit),
            None => SoftLimit::Unlimited,
        }
    }
    #[cfg(not(unix))]
    {
        SoftLimit::Limited(WANTED_NOFILE)
    }
}

fn open_file_count() -> Option<u64> {
    #[cfg(unix)]
    {
        let mut count = 0u64;
        for entry in std::fs::read_dir(fd_dir()).ok()? {
            if entry.is_ok() {
                count = count.saturating_add(1);
            }
        }
        // The directory descriptor itself is in the listing.
        Some(count.saturating_sub(1))
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
        let mut count = 0u32;
        if unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) } == 0 {
            None
        } else {
            Some(u64::from(count))
        }
    }
}

#[cfg(target_os = "linux")]
fn fd_dir() -> &'static str {
    "/proc/self/fd"
}

#[cfg(all(unix, not(target_os = "linux")))]
fn fd_dir() -> &'static str {
    "/dev/fd"
}

#[cfg(unix)]
fn rlimit_nofile() -> Option<libc::rlimit> {
    let mut limits = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limits) } != 0 {
        return None;
    }
    Some(limits)
}

#[cfg(unix)]
fn finite_rlim(value: libc::rlim_t) -> Option<u64> {
    if value == libc::RLIM_INFINITY {
        None
    } else {
        Some(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warns_once_at_eighty_percent() {
        let note = FdNote::new();
        assert!(note.observe(7, 10).is_none());
        let first = note.observe(8, 10).expect("80 percent warns");
        assert_eq!(first, "pmuxd: open files are at 8 of 10");
        for used in [8u64, 9, 10, 10, 100] {
            assert!(note.observe(used, 10).is_none(), "used {used}");
        }
    }

    #[test]
    fn a_zero_limit_does_not_consume_the_warning() {
        let note = FdNote::new();
        assert!(note.observe(100, 0).is_none());
        assert!(note.observe(8, 10).is_some());
    }

    #[test]
    fn status_line_reads_used_and_limit() {
        assert_eq!(
            format_status("12 8192\n").as_deref(),
            Some("fds:    12/8192")
        );
        assert_eq!(
            format_status("4 unlimited\n").as_deref(),
            Some("fds:    4/unlimited")
        );
        assert!(format_status("nope").is_none());
        assert!(format_status("12 8192 extra").is_none());
        assert!(format_status("many 8192").is_none());
    }

    #[test]
    fn budget_file_replaces_the_socket_extension() {
        assert_eq!(
            budget_path(Path::new("/tmp/prismattyc/pmux.sock")),
            Path::new("/tmp/prismattyc/pmux.fd-budget")
        );
    }

    #[test]
    fn note_publishes_the_count_beside_the_socket() {
        let dir = std::env::temp_dir().join(format!(
            "fd-budget-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("pmux.sock");
        // Keep the previous snapshot open across publication, as a status reader can.
        use std::io::Read;
        let path = budget_path(&socket);
        std::fs::write(&path, "7 42\n").unwrap();
        let mut reader = std::fs::File::open(&path).unwrap();
        note(&socket);
        let mut previous = String::new();
        reader.read_to_string(&mut previous).unwrap();
        assert_eq!(previous, "7 42\n");
        drop(reader);
        let text = std::fs::read_to_string(budget_path(&socket));
        let _ = std::fs::remove_dir_all(&dir);
        let text = text.unwrap();
        let mut parts = text.split_whitespace();
        let used: u64 = parts.next().unwrap().parse().unwrap();
        let limit = parts.next().unwrap();
        assert!(parts.next().is_none());
        assert!(used > 0, "{text}");
        assert!(
            limit == "unlimited" || limit.parse::<u64>().unwrap() > 0,
            "{text}"
        );
        assert!(format_status(&text).is_some(), "{text}");
    }
}
