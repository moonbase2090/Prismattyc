//! The window's event handlers: `App::window_event` passes each event here.

use super::*;

impl App {
    pub(super) fn on_redraw_requested(&mut self, event_loop: &ActiveEventLoop, id: WindowId) {
        // Drain on the paint path so a child-EOF wake that only
        // produced a redraw still runs the exit cascade.
        self.pump(event_loop, None, Some(id));
        if let Some(host) = self.windows.get_mut(&id) {
            // Output and scrollback can change the link under a stationary pointer.
            sync_chrome_hover(host);
            let pacing = host.arm_pace_callback;
            host.arm_pace_callback = false;
            let dirty = host.dirty;
            let skip = pacing && !dirty;
            if !skip {
                if let Err(e) = Self::paint(host) {
                    eprintln!("prismattyc-host: paint error: {e:#}");
                } else if dirty && host.a11y.is_some() {
                    // D-A3: focus and chrome names follow the host. A
                    // compositor expose with dirty=false does not rebuild
                    // the tree. update_if_active is a no-op without an AT.
                    publish_a11y(host);
                }
            }
            // Paint may overrun the splash deadline armed in pump().
            // A past WaitUntil can be missed, so request the already-due
            // frame here instead of waiting for a timer that will not fire.
            let splash_due = splash_overran_frame_deadline(
                host.splash
                    .as_ref()
                    .filter(|_| !host.window_occluded)
                    .and_then(splash::Splash::next_frame_at),
                Instant::now(),
            );
            if splash_due {
                host.dirty = true;
            }
            if wayland_surface(&host.window) {
                let still = host.dirty || self.drain_backlog;
                host.frame_pace = host.frame_pace.on_callback(still);
                if still {
                    host.arm_pace_callback = true;
                    host.window.request_redraw();
                }
            } else if splash_due {
                host.window.request_redraw();
            }
        }
        ui_events::flush(self);
    }
    pub(super) fn on_close_requested(&mut self, event_loop: &ActiveEventLoop, id: WindowId) {
        if let Some(host) = self.windows.get_mut(&id) {
            local_views::persist_and_restore(host, true);
            #[cfg(target_os = "macos")]
            macos_window::forget_window(&host.window);
        }
        self.windows.remove(&id);
        if self.windows.is_empty() {
            self.unregister_host_pid();
            event_loop.exit();
        }
    }
}
