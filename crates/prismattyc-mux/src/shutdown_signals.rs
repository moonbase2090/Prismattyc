//! What the system says before it ends the daemon: SIGTERM and SIGHUP on
//! Unix (launchd at logout and power-off, systemd at stop and shutdown, a
//! plain `kill`). Each one is handed to a callback on a background thread,
//! which ends the server in order so it saves first.
//!
//! The signal handler only writes the signal number to a pipe, which is safe
//! inside a handler; the reading thread does the rest. Handlers are reset to
//! the default action in every program the daemon starts, because `exec`
//! does that for caught signals.

/// Install the handlers. `on_signal` gets a short name ("SIGTERM") the first
/// time each signal arrives, on a background thread.
#[cfg(unix)]
pub fn install(on_signal: impl Fn(&'static str) + Send + 'static) -> std::io::Result<()> {
    use std::sync::atomic::Ordering;

    let mut fds = [0; 2];
    // SAFETY: `fds` is a valid two-element buffer for pipe() to fill.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let (read_fd, write_fd) = (fds[0], fds[1]);
    for fd in fds {
        // SAFETY: fcntl on descriptors this function just created.
        unsafe {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
    }
    // SAFETY: as above. A full pipe must never block the handler.
    unsafe {
        let flags = libc::fcntl(write_fd, libc::F_GETFL);
        libc::fcntl(write_fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
    }
    WRITE_FD.store(write_fd, Ordering::SeqCst);
    for signal in [libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: a zeroed sigaction with only the handler and flags set is
        // a valid argument; the handler is async-signal-safe (see `relay`).
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = relay as *const () as usize;
            action.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut action.sa_mask);
            if libc::sigaction(signal, &action, std::ptr::null_mut()) != 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
    }
    std::thread::Builder::new()
        .name("pmuxd-signals".into())
        .spawn(move || {
            let mut seen = Vec::new();
            loop {
                let mut byte = 0u8;
                // SAFETY: reads one byte into a local the thread owns.
                let read = unsafe { libc::read(read_fd, (&mut byte as *mut u8).cast(), 1) };
                if read == 1 {
                    let signal = i32::from(byte);
                    if !seen.contains(&signal) {
                        seen.push(signal);
                        on_signal(name(signal));
                    }
                } else if read < 0
                    && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
                {
                    continue;
                } else {
                    return;
                }
            }
        })?;
    Ok(())
}

#[cfg(unix)]
static WRITE_FD: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

/// The handler: one byte to the pipe, errno left as it was.
#[cfg(unix)]
extern "C" fn relay(signal: libc::c_int) {
    let fd = WRITE_FD.load(std::sync::atomic::Ordering::Relaxed);
    if fd < 0 {
        return;
    }
    // SAFETY: errno is thread-local; write(2) is async-signal-safe; the byte
    // is a local.
    unsafe {
        let errno = errno_location();
        let saved = *errno;
        let byte = u8::try_from(signal).unwrap_or(0);
        libc::write(fd, (&byte as *const u8).cast(), 1);
        *errno = saved;
    }
}

#[cfg(target_os = "linux")]
unsafe fn errno_location() -> *mut libc::c_int {
    libc::__errno_location()
}

#[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
unsafe fn errno_location() -> *mut libc::c_int {
    libc::__error()
}

#[cfg(all(
    unix,
    not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd"
    ))
))]
unsafe fn errno_location() -> *mut libc::c_int {
    libc::__errno()
}

#[cfg(unix)]
fn name(signal: i32) -> &'static str {
    match signal {
        libc::SIGTERM => "SIGTERM",
        libc::SIGHUP => "SIGHUP",
        _ => "a signal",
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_signal_reaches_the_callback_once_by_name() {
        let (tx, rx) = std::sync::mpsc::channel();
        install(move |name| {
            let _ = tx.send(name);
        })
        .unwrap();
        // SAFETY: raising a handled signal in this process.
        unsafe {
            libc::raise(libc::SIGHUP);
        }
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap(),
            "SIGHUP"
        );
        // SAFETY: as above.
        unsafe {
            libc::raise(libc::SIGHUP);
        }
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(300))
                .is_err(),
            "a repeat of the same signal is not reported again"
        );
    }
}
