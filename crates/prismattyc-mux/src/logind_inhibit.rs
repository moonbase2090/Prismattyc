//! A systemd-logind delay inhibitor for shutdown, so the daemon can save
//! before the machine powers off.
//!
//! The daemon takes the inhibitor on the system bus when it starts. When
//! logind announces the shutdown (`PrepareForShutdown(true)`), the callback
//! ends the daemon in order, which saves, and the daemon then drops the
//! inhibitor at once. logind waits at most `InhibitDelayMaxSec` (5 seconds by
//! default) for it, so the delay is bounded. Without logind or a system bus
//! the daemon runs as before; SIGTERM still saves.

use std::os::fd::OwnedFd;
use std::sync::{Arc, Mutex};

/// The held inhibitor. Dropping it, or [`Inhibitor::release`], lets the
/// shutdown go on.
pub struct Inhibitor {
    fd: Arc<Mutex<Option<OwnedFd>>>,
}

impl Inhibitor {
    pub fn release(&self) {
        if let Ok(mut fd) = self.fd.lock() {
            fd.take();
        }
    }
}

impl Drop for Inhibitor {
    fn drop(&mut self) {
        self.release();
    }
}

const WHY: &str = "Saving terminal sessions";

/// Take the inhibitor and call `on_shutdown` once when logind announces a
/// shutdown, on a background thread. An error, with the reason, when logind
/// or the system bus is unavailable.
pub fn start(on_shutdown: impl Fn() + Send + 'static) -> Result<Inhibitor, String> {
    let connection =
        zbus::blocking::Connection::system().map_err(|error| format!("no system bus: {error}"))?;
    let manager = zbus::blocking::Proxy::new(
        &connection,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .map_err(|error| format!("no logind: {error}"))?;
    // Subscribe before taking the inhibitor, so no announcement is missed.
    let announcements = manager
        .receive_signal("PrepareForShutdown")
        .map_err(|error| format!("cannot hear logind: {error}"))?;
    let fd: zbus::zvariant::OwnedFd = manager
        .call("Inhibit", &("shutdown", "Prismattyc", WHY, "delay"))
        .map_err(|error| format!("logind refused the inhibitor: {error}"))?;
    let fd = Arc::new(Mutex::new(Some(OwnedFd::from(fd))));
    std::thread::Builder::new()
        .name("pmuxd-logind".into())
        .spawn(move || {
            // Keep the connection alive for as long as the thread listens.
            let _connection = connection;
            for message in announcements {
                if message.body().deserialize::<bool>().unwrap_or(false) {
                    on_shutdown();
                    return;
                }
            }
        })
        .map_err(|error| format!("cannot start the logind listener: {error}"))?;
    Ok(Inhibitor { fd })
}
