// SPDX-License-Identifier: MIT
//! Startup work that runs on threads while the main thread builds the event
//! loop, the app state and the first window.
//!
//! - The bundled chrome fonts are parsed on a thread. `graphite::chrome_font`
//!   is a `OnceLock`, so a caller that needs them before the thread finishes
//!   waits for that parse instead of starting a second one.
//! - The terminal font the first window will use is parsed on a thread into
//!   the shared cache that `FontMetrics::load_with` reads. The warmup keeps
//!   that face alive until the first window has opened, since the cache
//!   holds faces only weakly.
//! - With the GPU present selected (`--gpu` in a `gpu` build), the wgpu
//!   instance, adapter and device are made on a thread; the first window's
//!   GPU present takes them and only makes its surface.
//! - The pmux server is started (or found running) on a thread, and
//!   `App::resumed` takes the result just before it opens the first window.
//!
//! If a thread cannot be spawned, the same work runs inline where it used to.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::JoinHandle;

use anyhow::Result;

/// Threads started at launch, and the results the first window needs.
#[derive(Default)]
pub(super) struct Warmup {
    pmuxd: Option<JoinHandle<Result<()>>>,
    terminal_font: Option<JoinHandle<Option<Arc<fontdue::Font>>>>,
}

impl Warmup {
    /// Start the warmup threads. `chrome_fonts` is whether the chrome style
    /// draws with the bundled chrome fonts; `terminal_font` is the configured
    /// primary font and extra fallbacks; `gpu` is whether the GPU present is
    /// selected.
    pub(super) fn start(
        chrome_fonts: bool,
        terminal_font: (Option<PathBuf>, Vec<PathBuf>),
        gpu: bool,
        pmux: PathBuf,
        socket: Option<PathBuf>,
    ) -> Self {
        if chrome_fonts {
            let spawned = std::thread::Builder::new()
                .name("warmup-chrome-fonts".into())
                .spawn(crate::graphite::preload_chrome_font);
            if spawned.is_err() {
                crate::graphite::preload_chrome_font();
            }
        }
        #[cfg(feature = "gpu")]
        if gpu {
            crate::gpu::start_warmup();
        }
        #[cfg(not(feature = "gpu"))]
        let _ = gpu;
        // Nothing waits on this thread: a window that loads first parses the
        // face itself, or waits for this parse if it is already running.
        let terminal_font = std::thread::Builder::new()
            .name("warmup-terminal-font".into())
            .spawn(move || {
                let (primary, fallbacks) = terminal_font;
                crate::raster::warm_terminal_font(primary.as_deref(), &fallbacks)
            })
            .ok();
        let pmuxd = socket.and_then(|socket| {
            std::thread::Builder::new()
                .name("warmup-pmuxd".into())
                .spawn(move || crate::daemon_startup::ensure_pmuxd_started(&pmux, &socket))
                .ok()
        });
        Self {
            pmuxd,
            terminal_font,
        }
    }

    /// Stop holding the warmed terminal face once the first window has
    /// loaded it; windows keep their own handles. Never waits.
    pub(super) fn release_terminal_font(&mut self) {
        self.terminal_font = None;
    }

    /// The pmux server start's result: the thread's, or the start run now
    /// when no thread was started for it (or it has been taken already).
    pub(super) fn pmuxd(&mut self, pmux: &Path, socket: Option<&Path>) -> Result<()> {
        if let Some(thread) = self.pmuxd.take() {
            return thread
                .join()
                .unwrap_or_else(|_| Err(anyhow::anyhow!("the pmuxd startup thread panicked")));
        }
        let socket = socket.ok_or_else(|| anyhow::anyhow!("mux socket path"))?;
        crate::daemon_startup::ensure_pmuxd_started(pmux, socket)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn the_first_window_takes_the_started_pmuxd_result() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("warmup-pmuxd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pmux = dir.join("pmux");
        std::fs::write(
            &pmux,
            "#!/bin/sh\necho 'started by the warmup thread' >&2\nexit 3\n",
        )
        .unwrap();
        std::fs::set_permissions(&pmux, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut warmup = Warmup::start(
            false,
            (None, Vec::new()),
            false,
            pmux,
            Some(dir.join("pmux.sock")),
        );
        // No socket here: only the thread started above can give this result.
        let error = warmup
            .pmuxd(Path::new("/nonexistent/pmux"), None)
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("started by the warmup thread"),
            "{error:#}"
        );
        // Taken once; a second call runs the start itself.
        let again = warmup
            .pmuxd(Path::new("/nonexistent/pmux"), None)
            .unwrap_err();
        assert_eq!(format!("{again:#}"), "mux socket path");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
