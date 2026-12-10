//! Hold the instance lock before starting any PTY children.

use std::fs::File;
use std::io;
use std::path::Path;

pub struct DaemonLock(File);

impl DaemonLock {
    pub fn acquire(socket: &Path) -> io::Result<Self> {
        if let Some(directory) = socket.parent() {
            crate::private_fs::create_dir(directory)?;
            repair_runtime_files(socket)?;
            #[cfg(windows)]
            crate::platform::require_private_directory(directory)?;
        }
        // Keep the inode after exit. Unlinking a lock lets a waiter and a
        // new opener acquire different files for the same instance.
        let mut file = crate::private_fs::open(
            &socket.with_extension("lock"),
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true),
        )?;
        crate::process_lock::acquire(&file, &socket.with_extension("lock"), "daemon")?;
        if matches!(
            crate::probe_socket_liveness(socket),
            crate::SocketLiveness::Live | crate::SocketLiveness::Foreign
        ) {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                "pmuxd is already running",
            ));
        }
        crate::process_lock::record_owner(&mut file, &socket.with_extension("lock"))?;
        Ok(Self(file))
    }

    /// A starter can own the instance before its socket is ready. Callers
    /// must wait for that owner instead of reporting their losing child as
    /// a failed startup. The probe never creates or removes the lock file.
    /// The lock file's descriptor, for a live update to keep across its exec.
    #[cfg(unix)]
    pub(crate) fn as_raw_fd(&self) -> std::os::fd::RawFd {
        use std::os::fd::AsRawFd;
        self.0.as_raw_fd()
    }

    /// Record this process as the owner of the instance lock on `socket`,
    /// which it already holds through a descriptor it inherited, as the
    /// standby does when it rolls an update back: the process recorded
    /// before it (the new server that failed) is gone, and a dead owner
    /// makes a server that is taking its panes back look stopped. The lock
    /// is a `flock`, so this second handle does not release it.
    #[cfg(unix)]
    pub(crate) fn record_holder(socket: &Path) -> io::Result<()> {
        let path = socket.with_extension("lock");
        let mut file = File::options().read(true).write(true).open(&path)?;
        crate::process_lock::record_owner(&mut file, &path)
    }

    /// The lock a previous server kept across a live update. Its flock is
    /// already held by this process. This process is recorded as its owner:
    /// a rollback serves from the standby's process, not the one that took
    /// the lock, and a dead owner makes the server look stopped.
    #[cfg(unix)]
    pub(crate) fn inherited(fd: std::os::fd::OwnedFd, socket: &Path) -> io::Result<Self> {
        let mut file = File::from(fd);
        crate::process_lock::record_owner(&mut file, &socket.with_extension("lock"))?;
        Ok(Self(file))
    }

    pub fn is_held(socket: &Path) -> io::Result<bool> {
        let file = match File::options()
            .read(true)
            .write(true)
            .open(socket.with_extension("lock"))
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        match crate::platform::try_lock_exclusive(&file) {
            Ok(()) => Ok(false),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(true),
            Err(error) => Err(error),
        }
    }

    /// A live instance still owns its lock even if it cannot answer a ping.
    /// Exclude this process so bind can reclaim a stale socket after startup.
    pub(crate) fn other_owner_pid(socket: &Path) -> Option<u32> {
        if !Self::is_held(socket).ok()? {
            return None;
        }
        let pid = crate::process_lock::recorded_pid(&socket.with_extension("lock"))?;
        (pid != std::process::id()
            && crate::procinfo::pid_alive(pid)
            && crate::procinfo::cmdline_matches_server(pid, socket))
        .then_some(pid)
    }

    /// The process recorded as holding the instance lock, while it is held.
    pub fn recorded_holder_pid(socket: &Path) -> Option<u32> {
        if !Self::is_held(socket).ok()? {
            return None;
        }
        crate::process_lock::recorded_pid(&socket.with_extension("lock"))
    }

    /// Older servers leave no trial record. The lock holder's open private
    /// hand-over file is evidence that it is transferring its live panes.
    pub fn legacy_handoff_in_progress(socket: &Path) -> bool {
        let Some(pid) = Self::recorded_holder_pid(socket) else {
            return false;
        };
        let dir = socket.parent().filter(|dir| !dir.as_os_str().is_empty());
        crate::procinfo::has_handoff_file(pid, dir.unwrap_or_else(|| Path::new(".")))
    }

    pub fn holder_description(socket: &Path) -> String {
        crate::process_lock::holder(&socket.with_extension("lock"))
    }

    pub fn publish_pid(&self, socket: &Path) -> io::Result<()> {
        let _ = &self.0;
        crate::private_fs::write(
            socket.with_extension("pid"),
            format!("{}\n", std::process::id()),
        )
    }
}

fn repair_runtime_files(socket: &Path) -> io::Result<()> {
    for extension in [
        "log",
        "pid",
        "fd-budget",
        "restart.log",
        "host.pid",
        "host.pid.lock",
        "host.render.json",
        "attach-tabs.json",
        "login.lock",
        "stopped",
    ] {
        crate::private_fs::repair_if_exists(&socket.with_extension(extension))?;
    }
    crate::private_fs::repair_if_exists(&crate::spaces_daemon_identity_path(socket))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_holder_records_itself_as_owner_and_keeps_the_lock() {
        let dir = std::env::temp_dir().join(format!("pmux-lock-holder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let socket = dir.join("pmux.sock");
        let lock = DaemonLock::acquire(&socket).unwrap();
        // A failed new server recorded itself, then went away.
        let path = socket.with_extension("lock");
        let mut file = File::options().write(true).open(&path).unwrap();
        file.set_len(0).unwrap();
        std::io::Write::write_all(&mut file, b"999999999\n").unwrap();
        std::fs::write(crate::process_lock::owner_path(&path), "999999999\n").unwrap();
        assert_eq!(crate::process_lock::recorded_pid(&path), Some(999_999_999));

        DaemonLock::record_holder(&socket).unwrap();
        assert_eq!(
            crate::process_lock::recorded_pid(&path),
            Some(std::process::id())
        );
        // The second handle closed without releasing the lock.
        assert!(DaemonLock::is_held(&socket).unwrap());
        drop(lock);
        assert!(!DaemonLock::is_held(&socket).unwrap());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
