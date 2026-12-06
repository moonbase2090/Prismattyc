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
    /// A key pressed or released in the window.
    pub(super) fn on_keyboard_input(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: WindowId,
        mut event: winit::event::KeyEvent,
        is_synthetic: bool,
    ) {
        let Some(host) = self.windows.get_mut(&id) else {
            return;
        };
        // Wayland can deliver KeyboardInput before ModifiersChanged for the
        // same physical chord. Fold modifier keys from this event into state.
        let prior_chord = host.modifiers.control_key() && host.modifiers.shift_key();
        apply_modifier_key_event(&mut host.modifiers, &event.logical_key, event.state);
        apply_modifier_physical(&mut host.modifiers, event.physical_key, event.state);
        let now_chord = host.modifiers.control_key() && host.modifiers.shift_key();
        if now_chord {
            host.footer_until = Some(Instant::now() + FOOTER_LINGER);
        }
        if prior_chord != now_chord {
            host.dirty = true;
            host.window.request_redraw();
        }

        if event.state != ElementState::Pressed {
            return;
        }
        // A window that gains focus while a key is held gets a
        // synthetic press for it (X11, Windows), then the real press
        // when it arrives. Acting on both would apply one key twice:
        // one Escape would close a dialog and the panel under it.
        // Modifier state above still follows synthetic events.
        if is_synthetic {
            return;
        }
        // Every dialog, menu and overlay below matches Escape by its
        // logical key. Name it one way however the platform reports it.
        if is_escape_event(&event) {
            event.logical_key = Key::Named(NamedKey::Escape);
        }
        if host.session_prompt.is_some() {
            let overlay = overlay_action(host, keybind::Context::Prompt, &event)
                .or_else(|| text_action(host, &event));
            session_prompt::dispatch_resolved(host, &event.logical_key, overlay, event.repeat);
            return;
        }
        // The splash owns all input while it is up, including when a
        // restore choice is waiting underneath. Nothing reaches the
        // session, the mux chords, or the new-window chord.
        if host.splash.is_some() {
            // Digits and letters match the character typed, so they
            // work on layouts where digits need Shift.
            let overlay = keybind::overlay_action(
                &host.keymap,
                keybind::Context::Splash,
                &event.logical_key,
                event.physical_key,
                host.modifiers,
                keybind::Facts::default(),
            );
            let quit = host.splash.is_some_and(|splash_state| {
                splash_key_plan(splash::action_for(splash_state.page, overlay))
                    == SplashKeyPlan::Quit
            });
            dispatch_splash_action(host, overlay);
            if quit {
                self.exit_code = 0;
                event_loop.exit();
                return;
            }
            sync_chrome_hover(host);
            host.window.request_redraw();
            return;
        }
        if host.restore_prompt.is_some() {
            let overlay = overlay_action(host, keybind::Context::Restore, &event);
            restore_prompt::dispatch_action(host, overlay, event.repeat);
            return;
        }
        if host.restart_modal.is_some() {
            let overlay = overlay_action(host, keybind::Context::Dialog, &event);
            restart_modal::dispatch_action(host, overlay);
            return;
        }
        if tab_overview::is_open(host) {
            tab_overview::dispatch_key(host, &event);
            return;
        }
        if server_card_accepts_input(host) {
            let overlay = overlay_action(host, keybind::Context::Card, &event);
            match server_state::card_key(&host.server, overlay) {
                server_state::CardKey::Act(action) => {
                    host.server_card_request = Some(action);
                    host.dirty = true;
                    host.window.request_redraw();
                    return;
                }
                server_state::CardKey::Swallow => return,
                server_state::CardKey::Pass => {}
            }
        }
        if host.space_rail.edit.is_some() {
            handle_space_name_key(host, &event);
            return;
        }
        if settings::handle_key(host, &event) {
            return;
        }
        if ime_blocks_host_keyboard(&host.preedit) {
            return;
        }
        // One key-table lookup per event (keybindings). Repeats never
        // fire one-shot actions; history scroll may repeat.
        let keymap = self.keymap.clone();
        let guest_alt = guest_alt_blocks_host_select(&host.emulator, host.mux.focused().content());
        let action_any = event_action(
            &keymap,
            &event,
            host.modifiers,
            terminal_facts(host, guest_alt),
        );
        let action = if event.repeat { None } else { action_any };
        if handle_transparency_key(host, &event, action) {
            host.window.request_redraw();
            return;
        }
        if dir_picker::handle_key(host, &event) {
            return;
        }
        match handle_palette_key(host, &event, action) {
            PaletteVerdict::NotHandled => {}
            PaletteVerdict::Consumed | PaletteVerdict::Close => {
                host.window.request_redraw();
                return;
            }
            PaletteVerdict::Run(selected) => {
                let modal = handle_transparency_key(host, &event, Some(selected))
                    || handle_theme_picker_key(host, &event, Some(selected))
                    || handle_space_picker_key(host, &event, Some(selected))
                    || handle_find_key(host, &event, Some(selected));
                if !modal {
                    match dispatch_action(host, selected, &self.cli.program, &self.cli.child_args) {
                        Dispatch::Exit => {
                            event_loop.exit();
                            return;
                        }
                        Dispatch::OpenWindow => {
                            let _ = self.event_proxy.send_event(UserAction::NewWindow);
                            return;
                        }
                        Dispatch::OpenConfig => {
                            let _ = self.event_proxy.send_event(UserAction::OpenConfig);
                            return;
                        }
                        Dispatch::Handled => {}
                    }
                }
                host.window.request_redraw();
                return;
            }
        }
        if let Some(menu_dispatch) =
            handle_context_menu_key(host, &event, &self.cli.program, &self.cli.child_args)
        {
            match menu_dispatch {
                Dispatch::Exit => {
                    event_loop.exit();
                    return;
                }
                Dispatch::OpenWindow => {
                    let _ = self.event_proxy.send_event(UserAction::NewWindow);
                    return;
                }
                Dispatch::OpenConfig => {
                    let _ = self.event_proxy.send_event(UserAction::OpenConfig);
                    return;
                }
                Dispatch::Handled => {}
            }
            host.window.request_redraw();
            return;
        }
        let rename_key = overlay_action(host, keybind::Context::Rail, &event) == Some("rename");
        if sidebar_f2_rename(host, rename_key, event.repeat) {
            host.window.request_redraw();
            return;
        }
        if handle_space_rail_key(host, &event) {
            host.window.request_redraw();
            return;
        }
        if handle_theme_picker_key(host, &event, action) {
            host.window.request_redraw();
            return;
        }
        if handle_space_picker_key(host, &event, action) {
            host.window.request_redraw();
            return;
        }
        if handle_rename_key(host, &event) {
            host.window.request_redraw();
            return;
        }
        if handle_find_key(host, &event, action) {
            host.window.request_redraw();
            return;
        }
        if overlay_action(host, keybind::Context::Caption, &event) == Some("dismiss")
            && handle_caption_escape(host)
        {
            host.window.request_redraw();
            return;
        }
        // Host selection actions yield inside a guest alt screen
        // (vim/less) exactly like the fixed selection keys do.
        let host_select =
            !guest_alt_blocks_host_select(&host.emulator, host.mux.focused().content());
        match action_any {
            Some(keybind::Action::ScrollLineUp) if host_select => {
                match dispatch_action(
                    host,
                    keybind::Action::ScrollLineUp,
                    &self.cli.program,
                    &self.cli.child_args,
                ) {
                    Dispatch::Exit => {
                        event_loop.exit();
                        return;
                    }
                    Dispatch::OpenWindow => {
                        let _ = self.event_proxy.send_event(UserAction::NewWindow);
                        return;
                    }
                    Dispatch::OpenConfig => {
                        let _ = self.event_proxy.send_event(UserAction::OpenConfig);
                        return;
                    }
                    Dispatch::Handled => {}
                }
                host.window.request_redraw();
                return;
            }
            Some(keybind::Action::ScrollLineDown) if host_select => {
                match dispatch_action(
                    host,
                    keybind::Action::ScrollLineDown,
                    &self.cli.program,
                    &self.cli.child_args,
                ) {
                    Dispatch::Exit => {
                        event_loop.exit();
                        return;
                    }
                    Dispatch::OpenWindow => {
                        let _ = self.event_proxy.send_event(UserAction::NewWindow);
                        return;
                    }
                    Dispatch::OpenConfig => {
                        let _ = self.event_proxy.send_event(UserAction::OpenConfig);
                        return;
                    }
                    Dispatch::Handled => {}
                }
                host.window.request_redraw();
                return;
            }
            _ => {}
        }
        if repeated_copy_action_is_consumed(action_any, event.repeat) {
            host.window.request_redraw();
            return;
        }
        if let Some(action) = action {
            {
                match dispatch_action(host, action, &self.cli.program, &self.cli.child_args) {
                    Dispatch::Exit => {
                        event_loop.exit();
                        return;
                    }
                    Dispatch::OpenWindow => {
                        let _ = self.event_proxy.send_event(UserAction::NewWindow);
                        return;
                    }
                    Dispatch::OpenConfig => {
                        let _ = self.event_proxy.send_event(UserAction::OpenConfig);
                        return;
                    }
                    Dispatch::Handled => {}
                }
                host.window.request_redraw();
                return;
            }
        }
        if !event.repeat
            && terminal_action(
                &host.keymap,
                &event.logical_key,
                event.physical_key,
                host.modifiers,
                terminal_facts(host, false),
            ) == Some("paste_fallback")
        {
            let _ = paste_clipboard_native(host);
            host.window.request_redraw();
            return;
        }
        if handle_selection_key(host, &event.logical_key, event.physical_key) {
            host.window.request_redraw();
            return;
        }
        if handle_placeholder_key(host, &event) {
            host.window.request_redraw();
            return;
        }
        // A [[key_sends]] chord sends its bytes in place of the key.
        if let Some(bytes) = host.keymap.send_for_key(
            &keybind::logical(&event.logical_key),
            keybind::physical(event.physical_key),
            keybind::mods(host.modifiers),
        ) {
            let _ = host.try_send_bytes(bytes.to_vec());
            return;
        }
        // The macOS line-edit keys send the shell's own bytes.
        let edit = terminal_action(
            &host.keymap,
            &event.logical_key,
            event.physical_key,
            host.modifiers,
            terminal_facts(host, guest_alt),
        );
        if let Some(bytes) = edit.and_then(line_edit_bytes) {
            let _ = host.try_send_bytes(bytes.to_vec());
            return;
        }
        // Named + Character + text + physical fallbacks (see keys.rs).
        // Space is NamedKey::Space; do not rely on Character(" ") alone.
        let text = event.text.as_ref().map(|s| s.as_str());
        if let Some(bytes) = keys::encode_key_event_with_modes(
            &event.logical_key,
            event.physical_key,
            text,
            host.modifiers,
            keys::KeyModes {
                kitty_flags: host.emulator.keyboard_flags(),
                modify_other_keys: host.emulator.modify_other_keys(),
                cursor_keys_app: host.emulator.cursor_keys_app(),
            },
        ) {
            let _ = host.try_send_bytes(bytes);
        }
        // The echo wakes the event loop. On Wayland an idle frame
        // commits in that turn instead of waiting for a callback.
    }
}
