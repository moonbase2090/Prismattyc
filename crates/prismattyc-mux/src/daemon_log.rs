//! Keep a daemon's log bounded.
//!
//! pmuxd writes its stdout and stderr to `<socket>.log`, opened for append by
//! whoever starts it, and keeps that file open for as long as it runs. Left
//! alone the file grows for the life of the login. When it passes
//! [`DAEMON_LOG_LIMIT`] it is moved to `<socket>.log.1`, replacing an older
//! one, and writing continues in a fresh file.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Rotate a daemon log larger than this.
pub const DAEMON_LOG_LIMIT: u64 = 32 * 1024 * 1024;

/// Largest log retained across a fresh spawn. A file of exactly 16 MiB is archived.
pub const STARTUP_LOG_LIMIT: u64 = 16 * 1024 * 1024 - 1;

/// How often a running daemon checks its own log.
pub const DAEMON_LOG_CHECK: Duration = Duration::from_secs(60);

/// Where a rotated log is kept: `pmux.log` becomes `pmux.log.1`.
#[must_use]
pub fn rotated_path(log: &Path) -> PathBuf {
    let mut name = log.file_name().unwrap_or_default().to_os_string();
    name.push(".1");
    log.with_file_name(name)
}

/// Move `log` aside when it is larger than `limit`, before a new daemon opens
/// it. Returns whether it moved.
pub fn rotate_if_over(log: &Path, limit: u64) -> io::Result<bool> {
    match std::fs::metadata(log) {
        Ok(meta) if meta.len() > limit => {}
        Ok(_) => return Ok(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    }
    std::fs::rename(log, rotated_path(log))?;
    Ok(true)
}

/// Rotate a log this process is writing through `fds`. Only the descriptors
/// open on `log` itself count: one that goes to a terminal or another file
/// keeps its destination, and with none on `log` nothing happens. Each
/// descriptor that was on `log` is pointed at the fresh file.
#[cfg(unix)]
pub fn rotate_open_log(log: &Path, limit: u64, fds: &[std::os::fd::RawFd]) -> io::Result<bool> {
    use std::os::fd::{AsRawFd, BorrowedFd};
    use std::os::unix::fs::MetadataExt;

    let meta = match std::fs::metadata(log) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if meta.len() <= limit {
        return Ok(false);
    }
    let mut on_log = Vec::new();
    for &fd in fds {
        // SAFETY: the caller passes descriptors that stay open for this call.
        let open = std::fs::File::from(unsafe { BorrowedFd::borrow_raw(fd) }.try_clone_to_owned()?)
            .metadata()?;
        if (open.dev(), open.ino()) == (meta.dev(), meta.ino()) {
            on_log.push(fd);
        }
    }
    if on_log.is_empty() {
        return Ok(false);
    }
    std::fs::rename(log, rotated_path(log))?;
    let fresh = crate::private_fs::append(log)?;
    for fd in on_log {
        // SAFETY: both descriptors are open; dup2 replaces `fd` atomically.
        if unsafe { libc::dup2(fresh.as_raw_fd(), fd) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(true)
}

/// Check this daemon's stdout and stderr log every [`DAEMON_LOG_CHECK`].
#[cfg(unix)]
pub fn spawn_rotation(log: PathBuf) -> io::Result<()> {
    std::thread::Builder::new()
        .name("pmuxd-log-rotate".into())
        .spawn(move || loop {
            std::thread::sleep(DAEMON_LOG_CHECK);
            match rotate_open_log(&log, DAEMON_LOG_LIMIT, &[1, 2]) {
                Ok(true) => eprintln!(
                    "pmuxd: log passed {} MiB; the earlier part is in {}",
                    DAEMON_LOG_LIMIT / (1024 * 1024),
                    rotated_path(&log).display()
                ),
                Ok(false) => {}
                Err(error) => eprintln!("pmuxd: could not rotate {}: {error}", log.display()),
            }
        })
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pmux-log-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_log_over_the_limit_moves_aside_and_replaces_the_older_copy() {
        let dir = scratch("spawn");
        let log = dir.join("pmux.log");
        std::fs::write(rotated_path(&log), b"oldest\n").unwrap();
        std::fs::write(&log, b"0123456789\n").unwrap();
        assert!(!rotate_if_over(&log, 11).unwrap(), "at the limit it stays");
        assert_eq!(std::fs::read(&log).unwrap(), b"0123456789\n");
        assert!(rotate_if_over(&log, 10).unwrap());
        assert!(!log.exists());
        assert_eq!(std::fs::read(rotated_path(&log)).unwrap(), b"0123456789\n");
        assert!(!rotate_if_over(&log, 10).unwrap(), "a missing log is fine");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn an_open_log_rotates_and_later_writes_land_in_the_fresh_file() {
        use std::io::Write;
        use std::os::fd::AsRawFd;
        let dir = scratch("open");
        let log = dir.join("pmux.log");
        let mut writer = crate::private_fs::append(&log).unwrap();
        writer.write_all(b"before rotation\n").unwrap();
        assert!(!rotate_open_log(&log, 1024, &[writer.as_raw_fd()]).unwrap());
        assert!(rotate_open_log(&log, 4, &[writer.as_raw_fd()]).unwrap());
        writer.write_all(b"after rotation\n").unwrap();
        assert_eq!(
            std::fs::read_to_string(rotated_path(&log)).unwrap(),
            "before rotation\n"
        );
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "after rotation\n");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn only_the_descriptors_on_the_log_follow_it_and_others_keep_their_file() {
        use std::io::Write;
        use std::os::fd::AsRawFd;
        let dir = scratch("mixed");
        let log = dir.join("pmux.log");
        let mut stdout_like = crate::private_fs::append(&log).unwrap();
        stdout_like.write_all(b"log line\n").unwrap();
        // The second descriptor is listed first, to show order does not decide.
        let errors = dir.join("stderr-elsewhere");
        let mut stderr_like = crate::private_fs::append(&errors).unwrap();
        assert!(
            rotate_open_log(&log, 4, &[stderr_like.as_raw_fd(), stdout_like.as_raw_fd()]).unwrap()
        );
        stdout_like.write_all(b"after\n").unwrap();
        stderr_like.write_all(b"error\n").unwrap();
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "after\n");
        assert_eq!(
            std::fs::read_to_string(rotated_path(&log)).unwrap(),
            "log line\n"
        );
        assert_eq!(std::fs::read_to_string(&errors).unwrap(), "error\n");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_descriptor_on_another_file_leaves_the_log_alone() {
        use std::io::Write;
        use std::os::fd::AsRawFd;
        let dir = scratch("other");
        let log = dir.join("pmux.log");
        std::fs::write(&log, b"someone else's log\n").unwrap();
        let mut elsewhere = crate::private_fs::append(&dir.join("terminal")).unwrap();
        assert!(!rotate_open_log(&log, 4, &[elsewhere.as_raw_fd()]).unwrap());
        elsewhere.write_all(b"x").unwrap();
        assert!(log.exists());
        assert!(!rotated_path(&log).exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
