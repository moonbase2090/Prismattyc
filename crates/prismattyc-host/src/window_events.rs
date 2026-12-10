//! The window's event handlers: `App::window_event` passes each event here.

use super::*;

impl App {
    /// A finger tap on Linux becomes the left click it stands for, sent back through
    /// `window_event`, so it takes every click path a mouse does. True when the event was a touch
    /// this handled.
    pub(super) fn touch_as_click(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: WindowId,
        event: &WindowEvent,
    ) -> bool {
        // A finger tap is handled as the left click it stands for, through every click path below.
        // On Linux (Wayland and X11) a touchscreen sends no mouse buttons of its own. Other
        // systems keep their touch handling as it is.
        let (true, WindowEvent::Touch(touch)) = (cfg!(target_os = "linux"), event) else {
            return false;
        };
        let Some(host) = self.windows.get_mut(&id) else {
            return true;
        };
        let slop = touch_tap::TAP_SLOP * host.window.scale_factor();
        for click in host.touch_tap.on_touch(touch, slop) {
            self.window_event(event_loop, id, click);
        }
        true
    }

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
            let deferred = if cfg!(target_os = "macos") && dirty && !skip {
                pace_deferral(host, Instant::now())
            } else {
                None
            };
            if let Some(due) = deferred {
                wake_no_later_than(event_loop, due);
            } else if !skip {
                host.frame_pacer.painted(Instant::now());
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
        if pointer_to_dialog(host, event)
            || server_card_click(host, event)
            || transparency_pointer(host, event)
        {
            return true;
        }
        self.pointer_to_open_menu(event_loop, id, event)
    }

    /// A pointer event while a picker, the palette, a menu or the splash is open: motion and
    /// leaving move the pointer over it, the wheel scrolls it, and a button goes to it. True when
    /// one was open.
    fn pointer_to_open_menu(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: WindowId,
        event: &WindowEvent,
    ) -> bool {
        let Some(host) = self.windows.get_mut(&id) else {
            return true;
        };
        if !menu_is_open(host) || !is_pointer_event(event) {
            return false;
        }
        match event {
            WindowEvent::CursorMoved { position, .. } => menu_pointer_moved(host, *position),
            WindowEvent::CursorLeft { .. } => {
                host.pointer_px = None;
                host.cursor_cell = None;
                host.last_app_mouse_cell = None;
            }
            WindowEvent::MouseWheel { delta, .. } => menu_wheel(host, delta),
            WindowEvent::MouseInput { state, button, .. } => {
                if self.menu_button(event_loop, id, *state, *button) {
                    return true;
                }
            }
            _ => unreachable!("modal pointer filter only admits pointer events"),
        }
        let Some(host) = self.windows.get_mut(&id) else {
            return true;
        };
        sync_chrome_hover(host);
        host.window.request_redraw();
        true
    }

    /// A button while a menu is open. True when the event is finished with: a resize handle took
    /// it, the folder picker is open, or a click ran an action that leaves the window.
    fn menu_button(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: WindowId,
        state: ElementState,
        button: MouseButton,
    ) -> bool {
        let Some(host) = self.windows.get_mut(&id) else {
            return true;
        };
        if state == ElementState::Released && button == MouseButton::Left {
            host.palette_thumb_drag = None;
        }
        if sidebar_resize::button(host, state, button) || rail_resize::button(host, state, button) {
            return true;
        }
        let left_press = state == ElementState::Pressed && button == MouseButton::Left;
        if left_press {
            if let Some((x, y)) = pointer_at(host) {
                if start_palette_scrollbar_drag(host, x, y) {
                    return true;
                }
            }
        }
        apply_palette_pointer(host);
        if host.dir_picker.is_some() {
            if left_press {
                if let Some((x, y)) = pointer_at(host) {
                    dir_picker::click(host, x, y);
                }
            }
            return true;
        }
        if !left_press {
            return false;
        }
        if self.click_palette(event_loop, id) {
            return true;
        }
        if let Some(host) = self.windows.get_mut(&id) {
            click_theme_picker(host);
            click_space_picker(host);
        }
        self.click_context_menu(event_loop, id)
    }

    /// A left click on a palette row runs it. True when that action leaves the window.
    fn click_palette(&mut self, event_loop: &ActiveEventLoop, id: WindowId) -> bool {
        let Some(host) = self.windows.get_mut(&id) else {
            return true;
        };
        if host.palette.is_none() {
            return false;
        }
        let Some(action) =
            pointer_at(host).and_then(|(x, y)| activate_palette_at_pointer(host, x, y))
        else {
            return false;
        };
        let dispatch =
            dispatch_palette_mouse_action(host, action, &self.cli.program, &self.cli.child_args);
        follow_dispatch(event_loop, &self.event_proxy, dispatch)
    }

    /// A left click on a context menu row runs it. True when that action leaves the window.
    fn click_context_menu(&mut self, event_loop: &ActiveEventLoop, id: WindowId) -> bool {
        let Some(host) = self.windows.get_mut(&id) else {
            return true;
        };
        if host.context_menu.is_none() {
            return false;
        }
        let Some(target) = pointer_at(host).and_then(|(x, y)| {
            host.palette_layout
                .as_ref()
                .and_then(|layout| palette_pointer_hit(layout, x, y))
        }) else {
            return false;
        };
        let row = match target {
            PalettePointerTarget::Filter(index) => {
                settings::select_section(host, index);
                return false;
            }
            PalettePointerTarget::Row(row) => row,
        };
        let dispatch = activate_context_menu(host, row, &self.cli.program, &self.cli.child_args);
        follow_dispatch(event_loop, &self.event_proxy, dispatch)
    }
    /// The window resized, the OS theme changed, or the window moved to a different scale.
    pub(super) fn on_window_metrics(&mut self, id: WindowId, event: WindowEvent) {
        let Some(host) = self.windows.get_mut(&id) else {
            return;
        };
        match event {
            WindowEvent::Resized(size) => {
                Self::resize_grid(host, size);
                host.window.request_redraw();
            }
            // Wayland compositors (Hyprland fractional scaling, KWin)
            // change scale without a logical resize. winit guarantees a
            // `Resized` after this event, so here we only swap in a font
            // rasterized at the new scale; the `Resized` arm refits the grid
            // with the new cell metrics.
            WindowEvent::ThemeChanged(_) => {
                // Only the follow-OS Prismattyc theme reacts (#145).
                if theme::follows_os(&host.theme) {
                    let current = host.theme.clone();
                    apply_host_theme(host, current);
                    host.window.request_redraw();
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                Self::refit_font_for_scale(host, scale_factor);
                host.window.request_redraw();
            }
            _ => {}
        }
    }

    /// The pointer moved or left, the wheel turned, or a button went down or up.
    pub(super) fn on_pointer(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CursorMoved { position, .. } => self.on_cursor_moved(id, position),
            WindowEvent::CursorLeft { .. } => self.on_cursor_left(id),
            WindowEvent::MouseWheel { delta, .. } => self.on_mouse_wheel(id, delta),
            WindowEvent::MouseInput { state, button, .. } => {
                self.on_mouse_input(event_loop, id, state, button)
            }
            _ => {}
        }
    }

    /// A key pressed or released in the window. Each stage below takes the key or passes it on.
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
        track_modifier_keys(host, &event);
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
        key_trace::input();
        // Every dialog, menu and overlay below matches Escape by its
        // logical key. Name it one way however the platform reports it.
        if is_escape_event(&event) {
            event.logical_key = Key::Named(NamedKey::Escape);
        }
        if self.key_to_prompt(event_loop, id, &event) || self.key_to_panel(id, &event) {
            return;
        }
        let Some(host) = self.windows.get_mut(&id) else {
            return;
        };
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
        if self.key_to_palette_or_menu(event_loop, id, &event, action)
            || self.key_to_open_overlay(id, &event, action)
            || self.key_to_binding(event_loop, id, &event, action_any, action)
        {
            return;
        }
        if let Some(host) = self.windows.get_mut(&id) {
            key_to_terminal(host, &event, guest_alt);
        }
    }

    /// A key for a dialog that owns the keyboard while it is up: the session prompt, the splash,
    /// the restore prompt or the restart dialog. True when one was up.
    fn key_to_prompt(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: WindowId,
        event: &winit::event::KeyEvent,
    ) -> bool {
        let Some(host) = self.windows.get_mut(&id) else {
            return true;
        };
        if host.session_prompt.is_some() {
            let overlay = overlay_action(host, keybind::Context::Prompt, event)
                .or_else(|| text_action(host, event));
            session_prompt::dispatch_resolved(host, &event.logical_key, overlay, event.repeat);
            return true;
        }
        // The splash owns all input while it is up, including when a
        // restore choice is waiting underneath. Nothing reaches the
        // session, the mux chords, or the new-window chord.
        if host.splash.is_some() {
            if splash_key(host, event) {
                self.exit_code = 0;
                event_loop.exit();
            }
            return true;
        }
        if host.restore_prompt.is_some() {
            let overlay = overlay_action(host, keybind::Context::Restore, event);
            restore_prompt::dispatch_action(host, overlay, event.repeat);
            return true;
        }
        if host.restart_modal.is_some() {
            let overlay = overlay_action(host, keybind::Context::Dialog, event);
            restart_modal::dispatch_action(host, overlay);
            return true;
        }
        false
    }

    /// A key for a panel that takes typing before any binding: the tab overview, the server
    /// card, a space name being edited, settings, or an input-method composition in progress.
    /// True when one took it.
    fn key_to_panel(&mut self, id: WindowId, event: &winit::event::KeyEvent) -> bool {
        let Some(host) = self.windows.get_mut(&id) else {
            return true;
        };
        if tab_overview::is_open(host) {
            tab_overview::dispatch_key(host, event);
            return true;
        }
        if server_card_accepts_input(host) {
            let overlay = overlay_action(host, keybind::Context::Card, event);
            match server_state::card_key(&host.server, overlay) {
                server_state::CardKey::Act(action) => {
                    host.server_card_request = Some(action);
                    host.dirty = true;
                    host.window.request_redraw();
                    return true;
                }
                server_state::CardKey::Swallow => return true,
                server_state::CardKey::Pass => {}
            }
        }
        if host.space_rail.edit.is_some() {
            handle_space_name_key(host, event);
            return true;
        }
        if let Some(dispatch) = settings::handle_key(host, event) {
            if dispatch == Dispatch::OpenConfig {
                let _ = self.event_proxy.send_event(UserAction::OpenConfig);
            }
            return true;
        }
        ime_blocks_host_keyboard(&host.preedit)
    }

    /// A key for the transparency panel, the folder picker, the command palette or a context
    /// menu. True when one took it.
    fn key_to_palette_or_menu(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: WindowId,
        event: &winit::event::KeyEvent,
        action: Option<keybind::Action>,
    ) -> bool {
        let Some(host) = self.windows.get_mut(&id) else {
            return true;
        };
        if handle_transparency_key(host, event, action) {
            host.window.request_redraw();
            return true;
        }
        if dir_picker::handle_key(host, event) {
            return true;
        }
        match handle_palette_key(host, event, action) {
            PaletteVerdict::NotHandled => {}
            PaletteVerdict::Consumed | PaletteVerdict::Close => {
                host.window.request_redraw();
                return true;
            }
            PaletteVerdict::Run(selected) => {
                let modal = handle_transparency_key(host, event, Some(selected))
                    || handle_theme_picker_key(host, event, Some(selected))
                    || handle_space_picker_key(host, event, Some(selected))
                    || handle_find_key(host, event, Some(selected));
                if !modal {
                    let dispatch =
                        dispatch_action(host, selected, &self.cli.program, &self.cli.child_args);
                    if follow_dispatch(event_loop, &self.event_proxy, dispatch) {
                        return true;
                    }
                }
                host.window.request_redraw();
                return true;
            }
        }
        let Some(dispatch) =
            handle_context_menu_key(host, event, &self.cli.program, &self.cli.child_args)
        else {
            return false;
        };
        if !follow_dispatch(event_loop, &self.event_proxy, dispatch) {
            host.window.request_redraw();
        }
        true
    }

    /// A key for an open picker, a name being edited, find, or the caption bar. True when one
    /// took it; the window repaints.
    fn key_to_open_overlay(
        &mut self,
        id: WindowId,
        event: &winit::event::KeyEvent,
        action: Option<keybind::Action>,
    ) -> bool {
        let Some(host) = self.windows.get_mut(&id) else {
            return true;
        };
        let rename_key = overlay_action(host, keybind::Context::Rail, event) == Some("rename");
        let taken = sidebar_f2_rename(host, rename_key, event.repeat)
            || handle_space_rail_key(host, event)
            || handle_theme_picker_key(host, event, action)
            || handle_space_picker_key(host, event, action)
            || handle_rename_key(host, event)
            || handle_find_key(host, event, action)
            || (overlay_action(host, keybind::Context::Caption, event) == Some("dismiss")
                && handle_caption_escape(host));
        if taken {
            host.window.request_redraw();
        }
        taken
    }

    /// A key bound to an action: history scroll (repeats allowed), a one-shot action, or the
    /// paste fallback. True when it was one.
    fn key_to_binding(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: WindowId,
        event: &winit::event::KeyEvent,
        action_any: Option<keybind::Action>,
        action: Option<keybind::Action>,
    ) -> bool {
        let Some(host) = self.windows.get_mut(&id) else {
            return true;
        };
        // Host selection actions yield inside a guest alt screen
        // (vim/less) exactly like the fixed selection keys do.
        let host_select =
            !guest_alt_blocks_host_select(&host.emulator, host.mux.focused().content());
        let scroll = action_any.filter(|action| {
            host_select
                && matches!(
                    action,
                    keybind::Action::ScrollLineUp | keybind::Action::ScrollLineDown
                )
        });
        if let Some(action) = scroll.or(action) {
            let dispatch = dispatch_action(host, action, &self.cli.program, &self.cli.child_args);
            if !follow_dispatch(event_loop, &self.event_proxy, dispatch) {
                host.window.request_redraw();
            }
            return true;
        }
        if repeated_copy_action_is_consumed(action_any, event.repeat) {
            host.window.request_redraw();
            return true;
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
            return true;
        }
        false
    }
    /// The pointer moved over the window.
    pub(super) fn on_cursor_moved(&mut self, id: WindowId, position: PhysicalPosition<f64>) {
        let Some(host) = self.windows.get_mut(&id) else {
            return;
        };
        if sidebar_resize::motion(host, position.x, position.y)
            || rail_resize::motion(host, position.x, position.y)
        {
            return;
        }
        host.pointer_px = Some((position.x, position.y));
        host.cursor_cell = cell_at_position(position, &host.font, &host.mux);
        if drag_palette_scrollbar_thumb(host) {
            return;
        }
        if link_click_takes_motion(host, position) {
            return;
        }
        if chrome_drag_moved(host) || layout_drag_moved(host) {
            sync_chrome_hover(host);
            host.window.request_redraw();
            return;
        }
        let hover_changed = sync_chrome_hover(host);
        if strip_or_scrollbar_drag_moved(host) {
            return;
        }
        motion_over_pane(host);
        if hover_changed {
            host.window.request_redraw();
        }
    }
    /// The pointer left the window.
    pub(super) fn on_cursor_left(&mut self, id: WindowId) {
        let Some(host) = self.windows.get_mut(&id) else {
            return;
        };
        host.pointer_px = None;
        host.cursor_cell = None;
        host.last_app_mouse_cell = None;
        if let Some(anchor) = host.link_click_gesture.cancel_press_for_drag() {
            begin_pointer_selection_with_clicks(host, anchor.pane, anchor.row, anchor.col, 1);
        }
        if sync_chrome_hover(host) {
            host.window.request_redraw();
        }
    }
    /// The wheel turned over the window.
    pub(super) fn on_mouse_wheel(&mut self, id: WindowId, delta: MouseScrollDelta) {
        let Some(host) = self.windows.get_mut(&id) else {
            return;
        };
        if scroll_graphite_sidebar(host, &delta) || scroll_graphite_side_rail(host, &delta) {
            host.window.request_redraw();
            return;
        }
        let shift = takes_mouse(host);
        let focused_pane = host.mux.focused_id();
        let pane_id = wheel_target_pane(
            focused_pane,
            host.cursor_cell.map(|(pane_id, _, _)| pane_id),
        );
        if pane_id != focused_pane {
            wheel_over_other_pane(host, pane_id, &delta, shift);
        } else {
            wheel_over_focused_pane(host, &delta, shift);
        }
        host.window.request_redraw();
    }
    /// A mouse button pressed or released over the window.
    pub(super) fn on_mouse_input(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: WindowId,
        state: ElementState,
        button: MouseButton,
    ) {
        let Some(host) = self.windows.get_mut(&id) else {
            return;
        };
        if state == ElementState::Released && button == MouseButton::Left {
            host.rail_thumb_drag = None;
            host.sidebar_thumb_drag = None;
            host.palette_thumb_drag = None;
        }
        if sidebar_resize::button(host, state, button) {
            return;
        }
        if rail_resize::button(host, state, button) {
            return;
        }
        let taken = match state {
            ElementState::Pressed => self.press_on_chrome(event_loop, id, button),
            ElementState::Released => release_on_chrome(host, button),
        };
        if !taken {
            if let Some(host) = self.windows.get_mut(&id) {
                button_to_pane(host, state, button);
            }
        }
    }

    /// A press on the window's chrome: the pane menu on a right click, the tab strip, Space rail
    /// or sidebar, then the layout controls. True when one took it.
    fn press_on_chrome(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: WindowId,
        button: MouseButton,
    ) -> bool {
        let Some(host) = self.windows.get_mut(&id) else {
            return true;
        };
        right_click_opens_pane_menu(host, button)
            || self.press_on_strip_or_rail(event_loop, id, button)
            || self.press_on_layout_controls(id, button)
    }

    /// A press on the Space rail, the tab strip or the sidebar. True when one took it.
    fn press_on_strip_or_rail(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: WindowId,
        button: MouseButton,
    ) -> bool {
        let Some(host) = self.windows.get_mut(&id) else {
            return true;
        };
        if handle_space_reorder_press(host, button) || handle_rail_click(host, button) {
            host.left_button_down = false;
            host.app_mouse_button = None;
            sync_chrome_hover(host);
            host.window.request_redraw();
            return true;
        }
        if button == MouseButton::Right
            && pointer_gesture(host, keybind::KeyName::MouseRight) != Some("pane_menu")
        {
            return false;
        }
        let click = strip_or_sidebar_click(host, button);
        self.follow_strip_click(event_loop, id, click)
    }

    /// Carries out a click on the tab strip or sidebar. True when the strip took it.
    fn follow_strip_click(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: WindowId,
        click: StripClickResult,
    ) -> bool {
        let Some(host) = self.windows.get_mut(&id) else {
            return true;
        };
        match click {
            StripClickResult::Exit => {
                event_loop.exit();
                return true;
            }
            StripClickResult::Handled => {
                host.left_button_down = false;
                host.app_mouse_button = None;
            }
            StripClickResult::Action(action) => {
                host.left_button_down = false;
                host.app_mouse_button = None;
                let dispatch =
                    dispatch_strip_action(host, action, &self.cli.program, &self.cli.child_args);
                if strip_dispatch_exits(event_loop, &self.event_proxy, dispatch) {
                    return true;
                }
            }
            StripClickResult::NotHandled => return false,
        }
        sync_chrome_hover(host);
        host.window.request_redraw();
        true
    }

    /// A press on a caption, a bell toast or a divider, then the pane controls. True when one
    /// took it.
    fn press_on_layout_controls(&mut self, id: WindowId, button: MouseButton) -> bool {
        let Some(host) = self.windows.get_mut(&id) else {
            return true;
        };
        if handle_caption_click(host, button, &self.cli.program, &self.cli.child_args) {
            host.left_button_down = false;
            host.app_mouse_button = None;
            host.suppress_left_release = true;
            sync_chrome_hover(host);
            host.window.request_redraw();
            return true;
        }
        if handle_bell_toast_click(host, button) {
            host.left_button_down = false;
            host.app_mouse_button = None;
            host.window.request_redraw();
            return true;
        }
        if handle_divider_press(host, button) {
            host.left_button_down = false;
            host.app_mouse_button = None;
            host.window.request_redraw();
            return true;
        }
        press_on_pane_controls(host, button)
    }
    /// Text or a composition from an input method.
    pub(super) fn on_ime(&mut self, id: WindowId, ime: Ime) {
        let Some(host) = self.windows.get_mut(&id) else {
            return;
        };
        if let Some(panel) = host.settings.as_mut() {
            if let Ime::Commit(text) = &ime {
                panel.paste(text);
            }
            host.dirty = true;
            host.window.request_redraw();
            return;
        }
        let route = ime_text_route(inline_editor(host), &ime, &mut host.preedit);
        apply_ime_text_route(host, route);
        host.dirty = true;
        host.window.request_redraw();
    }
    /// The held modifier keys changed.
    pub(super) fn on_modifiers_changed(&mut self, id: WindowId, m: winit::event::Modifiers) {
        let Some(host) = self.windows.get_mut(&id) else {
            return;
        };
        let prior_chord = host.modifiers.control_key() && host.modifiers.shift_key();
        host.modifiers = m.state();
        let now_chord = host.modifiers.control_key() && host.modifiers.shift_key();
        if now_chord {
            host.footer_until = Some(Instant::now() + FOOTER_LINGER);
        }
        // Show/hide bottom chord strip without resizing the PTY.
        if prior_chord != now_chord {
            host.dirty = true;
            host.window.request_redraw();
        }
    }
    /// The window gained or lost the keyboard focus.
    pub(super) fn on_focus_changed(&mut self, id: WindowId, focused: bool) {
        let Some(host) = self.windows.get_mut(&id) else {
            return;
        };
        host.window_focused = focused;
        if !focused {
            // The release of a modifier pressed while another window
            // had focus is never delivered here; a stale modifier
            // would make menus ignore keys.
            host.modifiers = ModifiersState::empty();
            if host.palette.take().is_some() {
                host.palette_layout = None;
                host.window
                    .set_title(&window_title(&host.mux, show_tab_strip(host)));
                host.dirty = true;
            }
            if host.context_menu.is_some() && !space_panel::keeps_on_focus_loss(host) {
                close_context_menu(host);
            }
            host.left_button_down = false;
            // A finger down when focus left may never lift here; it must not spoil later taps.
            host.touch_tap.forget();
            host.link_click_gesture.cancel_press();
            host.suppress_left_release = false;
            host.scrollbar_drag = None;
            if host.selection.active {
                host.selection.finish();
                queue_selection_announce(host);
            }
        } else {
            // The pulse was frozen while unfocused; repaint so the dot
            // resumes from the current phase instead of a stale step.
            host.dirty = true;
        }
        host.window.request_redraw();
    }
    /// The window became hidden or visible.
    pub(super) fn on_occluded(&mut self, id: WindowId, occluded: bool) {
        let Some(host) = self.windows.get_mut(&id) else {
            return;
        };
        host.window_occluded = occluded;
        if occluded {
            host.dirty |= host.pane_bells.cancel();
        }
        // Publish the occlusion state even when the status throttle
        // would otherwise defer this event.
        self.last_render_status = None;
        if !occluded {
            host.dirty = true;
            host.window.request_redraw();
        }
    }
}

/// Folds a modifier key from this event into the held modifiers. Wayland can deliver
/// KeyboardInput before ModifiersChanged for the same physical chord. Holding Ctrl+Shift shows
/// the chord footer; the window repaints when the chord starts or ends.
fn track_modifier_keys(host: &mut HostState, event: &winit::event::KeyEvent) {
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
}

/// A key on the splash. True when it chose Quit; otherwise the splash acted on it and the
/// window repaints.
fn splash_key(host: &mut HostState, event: &winit::event::KeyEvent) -> bool {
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
        splash_key_plan(splash::action_for(splash_state.page, overlay)) == SplashKeyPlan::Quit
    });
    dispatch_splash_action(host, overlay);
    if !quit {
        sync_chrome_hover(host);
        host.window.request_redraw();
    }
    quit
}

/// Carries out what a dispatched action asks of the app beyond its window: ending the event
/// loop, or opening a new window or the config. True when it asked for one of those.
fn follow_dispatch(
    event_loop: &ActiveEventLoop,
    proxy: &EventLoopProxy<UserAction>,
    dispatch: Dispatch,
) -> bool {
    match dispatch {
        Dispatch::Exit => event_loop.exit(),
        Dispatch::OpenWindow => {
            let _ = proxy.send_event(UserAction::NewWindow);
        }
        Dispatch::OpenConfig => {
            let _ = proxy.send_event(UserAction::OpenConfig);
        }
        Dispatch::Handled => return false,
    }
    true
}

/// A key no overlay or binding took: keyboard selection, a placeholder, a `[[key_sends]]`
/// chord, a line-edit key, or the key's own bytes to the focused pane.
fn key_to_terminal(host: &mut HostState, event: &winit::event::KeyEvent, guest_alt: bool) {
    if handle_selection_key(host, &event.logical_key, event.physical_key)
        || handle_placeholder_key(host, event)
    {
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
        key_trace::written();
    }
    // The echo wakes the event loop. On Wayland an idle frame
    // commits in that turn instead of waiting for a callback.
}

/// A right click that opens the pane menu over the pane under the pointer. True when it did.
fn right_click_opens_pane_menu(host: &mut HostState, button: MouseButton) -> bool {
    if button == MouseButton::Right
        && pointer_gesture(host, keybind::KeyName::MouseRight) == Some("pane_menu")
    {
        match right_click_route(sidebar_pointer_hit(host), host.cursor_cell.is_some()) {
            RightClickRoute::Sidebar | RightClickRoute::FallThrough => {}
            RightClickRoute::Pane => {
                if let Some((pane, _, _)) = host.cursor_cell {
                    let float_had_focus = host
                        .mux
                        .floated_pane()
                        .filter(|floated| *floated == host.mux.focused_id());
                    if host.mux.focus(pane) {
                        mark_layout_dirty(host);
                        host.window
                            .set_title(&window_title(&host.mux, show_tab_strip(host)));
                    }
                    host.left_button_down = false;
                    host.app_mouse_button = None;
                    open_context_menu(host, ContextMenuTarget::Pane(pane));
                    host.context_menu_float = float_had_focus;
                    host.window.request_redraw();
                    return true;
                }
            }
        }
    }
    false
}

/// A release that ends a drag on the chrome (a divider, a floating pane, a Space, a tab or a
/// scrollbar), or a left release that finishes a link click. True when one took it.
fn release_on_chrome(host: &mut HostState, button: MouseButton) -> bool {
    if host.divider_drag.take().is_some() {
        update_divider_cursor(host);
        host.window.request_redraw();
        return true;
    }
    if host.mux.end_float_drag() {
        store_current_float(host);
        host.cursor_cell = None;
        host.window.request_redraw();
        return true;
    }
    if finish_space_reorder_drag(host) {
        sync_chrome_hover(host);
        host.window.request_redraw();
        return true;
    }
    if finish_strip_drag(host) {
        sync_chrome_hover(host);
        host.window.request_redraw();
        return true;
    }
    if host.scrollbar_drag.take().is_some() {
        sync_chrome_hover(host);
        host.window.request_redraw();
        return true;
    }
    button == MouseButton::Left && left_release_on_link(host)
}

/// A left release while a link click is in progress: it ends a drag that became a selection,
/// opens the link after its delay, or selects from where the press began. True when it did.
fn left_release_on_link(host: &mut HostState) -> bool {
    if host.link_click_gesture.selecting_drag() {
        host.link_click_gesture.finish_drag();
        finish_pointer_selection(host);
        host.window.request_redraw();
        return true;
    }
    let (x, y) = host.pointer_px.unwrap_or((f64::NAN, f64::NAN));
    let target = link_target_at_cursor(host);
    match host.link_click_gesture.release(
        host.mux.focused_id(),
        target.as_ref(),
        x,
        y,
        Instant::now(),
    ) {
        link_click::Release::Deferred => {
            host.left_button_down = false;
            host.window.request_redraw();
            return true;
        }
        link_click::Release::Select(anchor) => {
            begin_pointer_selection_with_clicks(host, anchor.pane, anchor.row, anchor.col, 1);
            finish_pointer_selection(host);
            host.link_click_gesture.finish_drag();
            host.window.request_redraw();
            return true;
        }
        link_click::Release::Ignore => {}
    }
    false
}

/// A button over a pane: it focuses the pane on a press, then opens a link, reports the button
/// to an app that tracks the mouse, or starts or ends a selection.
fn button_to_pane(host: &mut HostState, state: ElementState, button: MouseButton) {
    let shift = takes_mouse(host);
    if state == ElementState::Pressed {
        if let Some(pane) = host.cursor_cell.map(|(pane, _, _)| pane) {
            if host.mux.focus(pane) {
                mark_layout_dirty(host);
                host.last_app_mouse_cell = None;
                host.window
                    .set_title(&window_title(&host.mux, show_tab_strip(host)));
            }
        }
    }
    let focused = host.mux.focused_id();
    let link_target = if button == MouseButton::Left
        && state == ElementState::Pressed
        && host.cursor_cell.is_some_and(|(pane, _, _)| pane == focused)
    {
        link_target_at_cursor(host)
    } else {
        None
    };
    let open_gesture = pointer_gesture(host, keybind::KeyName::MouseLeft) == Some("open_link");
    let link_click_allowed = link_click::open_allowed(
        host.link_click_mode,
        host.modifiers.is_empty(),
        open_gesture,
        shift,
        host.emulator.mouse_tracking().is_on(),
    );
    let url_openable = hyperlink::click_owns_url(link_click_allowed, link_target.is_some());
    let decision = mouse_input_decision(MouseInputContext {
        state,
        button,
        shift,
        url_openable,
        suppress_left_release: host.suppress_left_release,
        tracking: host.emulator.mouse_tracking(),
        guest_alt_blocks: guest_alt_blocks_host_select(
            &host.emulator,
            host.mux.focused().content(),
        ),
        cursor_cell: host.cursor_cell,
        left_button_down: host.left_button_down,
    });
    match decision {
        MouseInputDecision::OpenUrl => start_link_click(host, link_target),
        MouseInputDecision::SuppressLeftRelease => {
            let _ = take_suppressed_left_release(button, state, &mut host.suppress_left_release);
            host.window.request_redraw();
        }
        MouseInputDecision::App { button: app_button } => {
            report_button_to_app(host, state, app_button, focused)
        }
        MouseInputDecision::GuestAltBlock => {
            host.selection.clear();
            host.left_button_down = false;
            host.view_scroll = 0;
            host.dirty = true;
            host.window.request_redraw();
        }
        MouseInputDecision::BeginSelection { pane, row, col } => {
            begin_pointer_selection(host, pane, row, col);
            host.window.request_redraw();
        }
        MouseInputDecision::FinishSelection => {
            finish_pointer_selection(host);
            host.window.request_redraw();
        }
        MouseInputDecision::Ignore { clear_app_button } => {
            if clear_app_button {
                host.app_mouse_button = None;
            }
            if button == MouseButton::Left {
                host.window.request_redraw();
            }
        }
    }
}

/// A left press on a link the click may open: the first click arms the link click (it opens on
/// release unless the pointer drags), and a double or triple click selects instead.
fn start_link_click(host: &mut HostState, link_target: Option<link_click::Target>) {
    let (pane, row, col) = host.cursor_cell.expect("openable link hit");
    let target = link_target.expect("openable link target");
    let clicks = host.multi_click.on_left_down(pane, row, col);
    if clicks > 1 {
        host.link_click_gesture
            .on_multi_click(pane, row, col, clicks);
        begin_pointer_selection_with_clicks(host, pane, row, col, clicks);
    } else {
        let (x, y) = host.pointer_px.unwrap_or((0.0, 0.0));
        host.link_click_gesture.start(
            &target,
            link_click::Anchor {
                pane,
                row,
                col,
                x,
                y,
                threshold: link_click::drag_threshold(host.font.cell_w, host.font.cell_h),
            },
            Instant::now(),
        );
        host.selection.clear();
        host.keyboard_select_mode = false;
        host.left_button_down = true;
        host.dirty = true;
    }
    host.window.request_redraw();
}

/// A button reported to the app in the focused pane, which tracks the mouse. The press or
/// release goes out as a mouse report when the pointer is over that pane.
fn report_button_to_app(
    host: &mut HostState,
    state: ElementState,
    app_button: Option<u8>,
    focused: PaneId,
) {
    if let Some(code) = app_button {
        match state {
            ElementState::Pressed => host.app_mouse_button = Some(code),
            ElementState::Released => host.app_mouse_button = None,
        }
        if let Some((pane, row, col)) = host.cursor_cell.filter(|(pane, _, _)| *pane == focused) {
            let (is_release, is_motion) = match state {
                ElementState::Pressed => (false, false),
                ElementState::Released => (true, false),
            };
            if let Some(report) = encode_app_mouse_report(
                &host.emulator,
                col,
                row,
                code,
                is_release,
                is_motion,
                host.modifiers.alt_key(),
                host.modifiers.control_key(),
            ) {
                host.last_app_mouse_cell = Some((pane, row, col));
                host.selection.clear();
                host.keyboard_select_mode = false;
                host.left_button_down = false;
                let _ = host.try_send_bytes(report);
                host.dirty = true;
            }
        }
    }
    host.window.request_redraw();
}

/// The pointer's position in whole pixels, when it is a real point inside the window.
fn pointer_at(host: &HostState) -> Option<(usize, usize)> {
    host.pointer_px
        .filter(|(x, y)| x.is_finite() && y.is_finite() && *x >= 0.0 && *y >= 0.0)
        .map(|(x, y)| (x as usize, y as usize))
}

/// Motion, leaving, the wheel or a button: the events an open overlay takes from the pointer.
fn is_pointer_event(event: &WindowEvent) -> bool {
    matches!(
        event,
        WindowEvent::CursorMoved { .. }
            | WindowEvent::CursorLeft { .. }
            | WindowEvent::MouseWheel { .. }
            | WindowEvent::MouseInput { .. }
    )
}

/// A pointer event for a dialog that owns the pointer while it is up: the session prompt, the
/// restore prompt, the restart dialog or the tab overview. True when one took it.
fn pointer_to_dialog(host: &mut HostState, event: &WindowEvent) -> bool {
    session_prompt::handle_pointer(host, event)
        || restore_prompt::handle_pointer(host, event)
        || restart_modal::handle_pointer(host, event)
        || tab_overview::handle_pointer(host, event)
}

/// A left press on one of the server card's buttons while the card takes input. True when it
/// hit one.
fn server_card_click(host: &mut HostState, event: &WindowEvent) -> bool {
    if !server_card_accepts_input(host) {
        return false;
    }
    let WindowEvent::MouseInput {
        state: ElementState::Pressed,
        button: MouseButton::Left,
        ..
    } = event
    else {
        return false;
    };
    let Some(action) = host
        .pointer_px
        .and_then(|(x, y)| server_state::hit(&host.server_card_buttons, x as usize, y as usize))
    else {
        return false;
    };
    host.server_card_request = Some(action);
    host.dirty = true;
    host.window.request_redraw();
    true
}

/// Every pointer event goes to the transparency panel while it is open. True when it was.
fn transparency_pointer(host: &mut HostState, event: &WindowEvent) -> bool {
    if host.transparency.is_none() || !is_pointer_event(event) {
        return false;
    }
    handle_transparency_pointer(host, event);
    sync_chrome_hover(host);
    host.window.request_redraw();
    true
}

/// True while a picker, the palette, a menu or the splash is open over the window.
fn menu_is_open(host: &HostState) -> bool {
    host.theme_picker.is_some()
        || host.palette.is_some()
        || host.space_picker.is_some()
        || host.context_menu.is_some()
        || host.splash.is_some()
}

/// The pointer moved over an open menu: it hovers the menu's rows, never a terminal cell.
fn menu_pointer_moved(host: &mut HostState, position: PhysicalPosition<f64>) {
    host.pointer_px = Some((position.x, position.y));
    host.cursor_cell = None;
    apply_palette_pointer(host);
    if sync_chrome_hover(host) {
        host.window.request_redraw();
    }
}

/// The wheel over an open menu scrolls settings, the palette or a picker, whichever is up.
fn menu_wheel(host: &mut HostState, delta: &MouseScrollDelta) {
    if settings_wheel(host, delta) {
        return;
    }
    if host.palette.is_some() {
        scroll_palette_with_wheel(host, delta);
    } else if host.theme_picker.is_some() {
        scroll_theme_picker_with_wheel(host, delta);
    } else if host.space_picker.is_some() {
        scroll_space_picker_with_wheel(host, delta);
    } else {
        apply_palette_pointer(host);
    }
}

/// The wheel scrolls the settings panel's rows, three per line step. True when settings is open.
fn settings_wheel(host: &mut HostState, delta: &MouseScrollDelta) -> bool {
    let Some(panel) = host.settings.as_mut() else {
        return false;
    };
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
    true
}

/// A left click in the theme picker (on the Graphite chrome) picks the theme under it.
fn click_theme_picker(host: &mut HostState) {
    if host.theme_picker.is_some() && host.mux.geom().chrome.graphite {
        if let Some((x, y)) = pointer_at(host) {
            activate_theme_picker_at_pointer(host, x, y);
        }
    }
}

/// A left click in the Space picker, when no palette is over it, picks the Space under it.
fn click_space_picker(host: &mut HostState) {
    if host.space_picker.is_some() && host.palette.is_none() {
        if let Some((x, y)) = pointer_at(host) {
            activate_space_menu_at_pointer(host, x, y);
        }
    }
}

/// Motion during a link click: past the drag threshold it starts a selection from the press;
/// until then the link click owns the pointer and the window only repaints. True in that case.
fn link_click_takes_motion(host: &mut HostState, position: PhysicalPosition<f64>) -> bool {
    if let Some(anchor) = host.link_click_gesture.moved(position.x, position.y) {
        begin_pointer_selection_with_clicks(host, anchor.pane, anchor.row, anchor.col, 1);
    }
    if host.link_click_gesture.owns_pointer() && !host.link_click_gesture.selecting_drag() {
        host.window.request_redraw();
        return true;
    }
    false
}

/// Motion that moves a Space being reordered or a Graphite scroll thumb. True when one moved.
fn chrome_drag_moved(host: &mut HostState) -> bool {
    handle_space_reorder_drag_move(host)
        || drag_graphite_side_thumb(host)
        || drag_graphite_sidebar_thumb(host)
}

/// Motion that moves a pane divider or a floating pane. True when one moved.
fn layout_drag_moved(host: &mut HostState) -> bool {
    handle_divider_drag_move(host) || handle_float_drag_move(host)
}

/// Motion that moves a tab being dragged (refitting the layout while the drag is live) or a
/// scrollbar thumb. True when one moved; the window repaints.
fn strip_or_scrollbar_drag_moved(host: &mut HostState) -> bool {
    if handle_strip_drag_move(host) {
        if host.strip_drag.as_ref().is_some_and(|drag| drag.active) {
            App::refit_geom(host, host.window.inner_size(), Some("tab drag"));
        }
        sync_chrome_hover(host);
        host.window.request_redraw();
        return true;
    }
    if handle_scrollbar_drag(host) {
        host.window.request_redraw();
        return true;
    }
    false
}

/// Motion over the focused pane: reported to an app that tracks the mouse, or extending a
/// selection while the left button is held.
fn motion_over_pane(host: &mut HostState) {
    let focused = host.mux.focused_id();
    let app_owns_mouse = host.emulator.mouse_tracking().is_on()
        && !takes_mouse(host)
        && !host.link_click_gesture.selecting_drag();
    if app_owns_mouse {
        report_motion_to_app(host, focused);
    } else if host.left_button_down && host.selection.active {
        extend_selection_to_pointer(host, focused);
    }
}

/// Reports motion to the app in the focused pane once per cell, with the held button or none.
fn report_motion_to_app(host: &mut HostState, focused: PaneId) {
    if let Some((pane, row, col)) = host.cursor_cell.filter(|(pane, _, _)| *pane == focused) {
        let cell = (pane, row, col);
        if host.last_app_mouse_cell != Some(cell) {
            let button = host.app_mouse_button.unwrap_or(3);
            if let Some(report) = encode_app_mouse_report(
                &host.emulator,
                col,
                row,
                button,
                false,
                true,
                host.modifiers.alt_key(),
                host.modifiers.control_key(),
            ) {
                let _ = host.try_send_bytes(report);
            }
            host.last_app_mouse_cell = Some(cell);
        }
    }
}

/// Extends the selection to the cell under the pointer in the focused pane.
fn extend_selection_to_pointer(host: &mut HostState, focused: PaneId) {
    if let Some((_, row, col)) = host.cursor_cell.filter(|(pane, _, _)| *pane == focused) {
        let abs = host.mux.focused().content().abs_row_at_view(row);
        host.selection.update(abs, col);
        host.dirty = true;
        host.window.request_redraw();
    }
}

/// The wheel over a pane other than the focused one: reported to its app or panning its view,
/// as that pane's own modes decide.
fn wheel_over_other_pane(
    host: &mut HostState,
    pane_id: PaneId,
    delta: &MouseScrollDelta,
    shift: bool,
) {
    let Some(pane) = host.mux.pane(pane_id) else {
        return;
    };
    let decision = wheel_decision(
        wheel_input(delta, host.font.cell_h),
        pane_wheel_context(pane, shift, true),
    );
    match decision {
        WheelDecision::App { button } => wheel_report_to_pane(host, pane_id, button),
        WheelDecision::Host { rows } => pan_pane_view_scroll(host, pane_id, rows),
        WheelDecision::Consume => {}
    }
}

/// Sends a wheel step to the app in an unfocused pane, at the cell under the pointer.
fn wheel_report_to_pane(host: &mut HostState, pane_id: PaneId, button: u8) {
    if let Some((_, row, col)) = host
        .cursor_cell
        .filter(|(hovered, _, _)| *hovered == pane_id)
    {
        let report = host.mux.pane(pane_id).and_then(|pane| {
            encode_app_mouse_report(
                &pane.emulator,
                col,
                row,
                button,
                false,
                false,
                host.modifiers.alt_key(),
                host.modifiers.control_key(),
            )
        });
        if let Some(report) = report {
            if let Some(pane) = host.mux.pane(pane_id) {
                let _ = pane.try_send_bytes(report);
            }
        }
    }
}

/// The wheel over the focused pane: reported to its app, or scrolling the history.
fn wheel_over_focused_pane(host: &mut HostState, delta: &MouseScrollDelta, shift: bool) {
    let app_cursor_over_pane = host
        .cursor_cell
        .is_some_and(|(pane, _, _)| pane == host.mux.focused_id());
    let decision = wheel_decision(
        wheel_input(delta, host.font.cell_h),
        WheelContext {
            shift,
            app_wheel: host.emulator.reports_app_wheel(),
            app_cursor_over_pane,
            alt_active: host.emulator.screen().alt_active(),
            page_rows: host.rows,
        },
    );
    match decision {
        WheelDecision::App { button } => wheel_report_to_focused(host, button),
        WheelDecision::Host { rows } => pan_view_scroll(host, rows),
        WheelDecision::Consume => {}
    }
}

/// Sends a wheel step to the app in the focused pane, at the cell under the pointer.
fn wheel_report_to_focused(host: &mut HostState, button: u8) {
    if let Some((_, row, col)) = host
        .cursor_cell
        .filter(|(pane, _, _)| *pane == host.mux.focused_id())
    {
        if let Some(report) = encode_app_mouse_report(
            &host.emulator,
            col,
            row,
            button,
            false,
            false,
            host.modifiers.alt_key(),
            host.modifiers.control_key(),
        ) {
            let _ = host.try_send_bytes(report);
        }
    }
}

/// Which handles a press on the chrome: the sidebar's tree in sidebar mode or over an arrange
/// control, otherwise the tab strip.
fn strip_or_sidebar_click(host: &mut HostState, button: MouseButton) -> StripClickResult {
    // Sidebar mode routes presses through the tree instead
    // of the (unpainted, possibly stale) tab strip.
    let sidebar = sidebar_mode(host);
    if sidebar
        || pointer_cells(host)
            .and_then(|(x, y)| arrange_hit_at(host, x, y))
            .is_some()
    {
        handle_sidebar_click(host, button)
    } else {
        handle_strip_click(host, button)
    }
}

/// Follows a strip action beyond the window: ending the loop (true), or opening a new window or
/// the config, after which the strip still repaints.
fn strip_dispatch_exits(
    event_loop: &ActiveEventLoop,
    proxy: &EventLoopProxy<UserAction>,
    dispatch: Dispatch,
) -> bool {
    if matches!(dispatch, Dispatch::Exit) {
        event_loop.exit();
        return true;
    }
    follow_dispatch(event_loop, proxy, dispatch);
    false
}

/// A press on a floating pane's dock button or frame, a scrollbar, or a pane's handle. True when
/// one took it.
fn press_on_pane_controls(host: &mut HostState, button: MouseButton) -> bool {
    if handle_dock_button_press(host, button) {
        host.left_button_down = false;
        host.app_mouse_button = None;
        host.suppress_left_release = true;
        host.window.request_redraw();
        return true;
    }
    if handle_float_drag_press(host, button) {
        host.left_button_down = false;
        host.app_mouse_button = None;
        host.window.request_redraw();
        return true;
    }
    if handle_scrollbar_press(host, button) {
        host.app_mouse_button = None;
        sync_chrome_hover(host);
        host.window.request_redraw();
        return true;
    }
    if handle_pane_handle_press(host, button) {
        host.window.request_redraw();
        return true;
    }
    false
}
