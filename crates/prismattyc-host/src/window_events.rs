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
    /// Gives a pointer event to whatever is open over the window (prompts, the restart modal, the tab
    /// overview, the server card, the transparency panel, pickers and menus). True when one took it.
    pub(super) fn route_pointer_to_overlays(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: WindowId,
        event: &WindowEvent,
    ) -> bool {
        let Some(host) = self.windows.get_mut(&id) else {
            return true;
        };
        if matches!(
            &event,
            WindowEvent::CursorMoved { .. } | WindowEvent::MouseInput { .. }
        ) {
            drag_trace(|| format!("{event:?} at_px={:?}", host.pointer_px));
        }
        if session_prompt::handle_pointer(host, &event) {
            return true;
        }
        if restore_prompt::handle_pointer(host, &event) {
            return true;
        }
        if restart_modal::handle_pointer(host, &event) {
            return true;
        }
        if tab_overview::handle_pointer(host, &event) {
            return true;
        }
        if server_card_accepts_input(host) {
            if let WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } = &event
            {
                if let Some(action) = host.pointer_px.and_then(|(x, y)| {
                    server_state::hit(&host.server_card_buttons, x as usize, y as usize)
                }) {
                    host.server_card_request = Some(action);
                    host.dirty = true;
                    host.window.request_redraw();
                    return true;
                }
            }
        }
        if host.transparency.is_some()
            && matches!(
                &event,
                WindowEvent::CursorMoved { .. }
                    | WindowEvent::CursorLeft { .. }
                    | WindowEvent::MouseWheel { .. }
                    | WindowEvent::MouseInput { .. }
            )
        {
            handle_transparency_pointer(host, &event);
            sync_chrome_hover(host);
            host.window.request_redraw();
            return true;
        }

        if (host.theme_picker.is_some()
            || host.palette.is_some()
            || host.space_picker.is_some()
            || host.context_menu.is_some()
            || host.splash.is_some())
            && matches!(
                &event,
                WindowEvent::CursorMoved { .. }
                    | WindowEvent::CursorLeft { .. }
                    | WindowEvent::MouseWheel { .. }
                    | WindowEvent::MouseInput { .. }
            )
        {
            match &event {
                WindowEvent::CursorMoved { position, .. } => {
                    host.pointer_px = Some((position.x, position.y));
                    host.cursor_cell = None;
                    apply_palette_pointer(host);
                    if sync_chrome_hover(host) {
                        host.window.request_redraw();
                    }
                }
                WindowEvent::CursorLeft { .. } => {
                    host.pointer_px = None;
                    host.cursor_cell = None;
                    host.last_app_mouse_cell = None;
                }
                WindowEvent::MouseWheel { delta, .. } => {
                    if let Some(panel) = host.settings.as_mut() {
                        let rows = match delta {
                            MouseScrollDelta::LineDelta(_, y) => (-*y * 3.0).round() as i32,
                            MouseScrollDelta::PixelDelta(position) => {
                                (-position.y / host.font.cell_h.max(1) as f64).round() as i32
                            }
                        };
                        panel.scroll_rows(rows);
                        if let Some(menu) = host.context_menu.as_mut() {
                            menu.selected = panel.selected();
                        }
                        host.dirty = true;
                    } else if host.palette.is_some() {
                        scroll_palette_with_wheel(host, delta);
                    } else if host.theme_picker.is_some() {
                        scroll_theme_picker_with_wheel(host, delta);
                    } else if host.space_picker.is_some() {
                        scroll_space_picker_with_wheel(host, delta);
                    } else {
                        apply_palette_pointer(host);
                    }
                }
                WindowEvent::MouseInput { state, button, .. } => {
                    if sidebar_resize::button(host, *state, *button) {
                        return true;
                    }
                    if rail_resize::button(host, *state, *button) {
                        return true;
                    }
                    apply_palette_pointer(host);
                    if host.dir_picker.is_some() {
                        if *state == ElementState::Pressed && *button == MouseButton::Left {
                            if let Some((x, y)) = host.pointer_px.filter(|(x, y)| {
                                x.is_finite() && y.is_finite() && *x >= 0.0 && *y >= 0.0
                            }) {
                                dir_picker::click(host, x as usize, y as usize);
                            }
                        }
                        return true;
                    }
                    if host.palette.is_some()
                        && *state == ElementState::Pressed
                        && *button == MouseButton::Left
                    {
                        let action = host.pointer_px.and_then(|(x, y)| {
                            (x.is_finite() && y.is_finite() && x >= 0.0 && y >= 0.0)
                                .then(|| activate_palette_at_pointer(host, x as usize, y as usize))
                                .flatten()
                        });
                        if let Some(action) = action {
                            match dispatch_palette_mouse_action(
                                host,
                                action,
                                &self.cli.program,
                                &self.cli.child_args,
                            ) {
                                Dispatch::Exit => {
                                    event_loop.exit();
                                    return true;
                                }
                                Dispatch::OpenWindow => {
                                    let _ = self.event_proxy.send_event(UserAction::NewWindow);
                                    return true;
                                }
                                Dispatch::OpenConfig => {
                                    let _ = self.event_proxy.send_event(UserAction::OpenConfig);
                                    return true;
                                }
                                Dispatch::Handled => {}
                            }
                        }
                    }
                    if host.theme_picker.is_some()
                        && host.mux.geom().chrome.graphite
                        && *state == ElementState::Pressed
                        && *button == MouseButton::Left
                    {
                        if let Some((x, y)) = host.pointer_px.filter(|(x, y)| {
                            x.is_finite() && y.is_finite() && *x >= 0.0 && *y >= 0.0
                        }) {
                            activate_theme_picker_at_pointer(host, x as usize, y as usize);
                        }
                    }
                    if host.space_picker.is_some()
                        && host.palette.is_none()
                        && *state == ElementState::Pressed
                        && *button == MouseButton::Left
                    {
                        if let Some((x, y)) = host.pointer_px.filter(|(x, y)| {
                            x.is_finite() && y.is_finite() && *x >= 0.0 && *y >= 0.0
                        }) {
                            activate_space_menu_at_pointer(host, x as usize, y as usize);
                        }
                    }
                    if host.context_menu.is_some()
                        && *state == ElementState::Pressed
                        && *button == MouseButton::Left
                    {
                        let row = host.pointer_px.and_then(|(x, y)| {
                            (x.is_finite() && y.is_finite() && x >= 0.0 && y >= 0.0)
                                .then(|| {
                                    host.palette_layout.as_ref().and_then(|layout| {
                                        palette_hit(layout, x as usize, y as usize)
                                    })
                                })
                                .flatten()
                        });
                        if let Some(row) = row {
                            match activate_context_menu(
                                host,
                                row,
                                &self.cli.program,
                                &self.cli.child_args,
                            ) {
                                Dispatch::Exit => {
                                    event_loop.exit();
                                    return true;
                                }
                                Dispatch::OpenWindow => {
                                    let _ = self.event_proxy.send_event(UserAction::NewWindow);
                                    return true;
                                }
                                Dispatch::OpenConfig => {
                                    let _ = self.event_proxy.send_event(UserAction::OpenConfig);
                                    return true;
                                }
                                Dispatch::Handled => {}
                            }
                        }
                    }
                }
                _ => unreachable!("modal pointer filter only admits pointer events"),
            }
            sync_chrome_hover(host);
            host.window.request_redraw();
            return true;
        }
        false
    }
}
