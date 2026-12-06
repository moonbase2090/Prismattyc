//! The window's event handlers, driven through `App::window_event` in a real window on a private
//! X display, as the platform would deliver the events. Each check sets up the state a handler
//! reads, sends one event, and asserts what the handler changed.

use super::*;
use winit::platform::x11::EventLoopBuilderExtX11;

const CHILD_ENV: &str = "PRISMATTYC_RENDER_TEST_CHILD";

#[test]
fn window_events_reach_their_handlers() {
    if std::env::var_os(CHILD_ENV).is_none() {
        render_window_tests::run_in_private_display(
            "window_events_tests::window_events_reach_their_handlers",
        );
        return;
    }
    run_in_window(|app, event_loop, id| {
        pointer_motion_and_leaving(app, event_loop, id);
        modifier_chord_shows_the_footer(app, event_loop, id);
        focus_loss_drops_held_state(app, event_loop, id);
        occlusion_is_recorded(app, event_loop, id);
        input_method_text(app, event_loop, id);
        wheel_scrolls_the_history(app, event_loop, id);
        closing_the_last_window_empties_the_app(app, event_loop, id);
    });
    std::fs::write(
        std::env::var_os(render_window_tests::RESULT_ENV).unwrap(),
        b"complete",
    )
    .unwrap();
}

/// Opens one window and runs `checks` on it inside the event loop.
fn run_in_window(checks: fn(&mut App, &ActiveEventLoop, WindowId)) {
    struct Proof {
        app: App,
        checks: fn(&mut App, &ActiveEventLoop, WindowId),
        done: bool,
    }
    impl ApplicationHandler<UserAction> for Proof {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            if self.done {
                return;
            }
            let id = self.app.open_window(event_loop, false).unwrap();
            (self.checks)(&mut self.app, event_loop, id);
            self.done = true;
            self.app.windows.clear();
            event_loop.exit();
        }

        fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
    }

    let event_loop = EventLoop::<UserAction>::with_user_event()
        .with_x11()
        .with_any_thread(true)
        .build()
        .unwrap();
    let cli = Cli::parse(["--no-splash", "/bin/cat"].into_iter().map(String::from)).unwrap();
    let config = config::ConfigFile {
        a11y: Some(config::A11ySection {
            os_tree: Some(false),
            announce: Some(false),
        }),
        ..config::ConfigFile::default()
    };
    let app = App::new(cli, config, None, event_loop.create_proxy()).unwrap();
    let mut proof = Proof {
        app,
        checks,
        done: false,
    };
    event_loop.run_app(&mut proof).unwrap();
    assert!(proof.done, "the event loop must run the window checks");
}

fn host(app: &mut App, id: WindowId) -> &mut HostState {
    app.windows.get_mut(&id).unwrap()
}

/// Nothing open over the window, so events reach the terminal.
fn quiet(host: &mut HostState) {
    host.palette = None;
    host.palette_layout = None;
    host.find.active = false;
    host.theme_picker = None;
    host.transparency = None;
    host.space_panel = None;
    host.context_menu = None;
    host.context_menu_target = None;
    host.space_picker = None;
    host.session_prompt = None;
    host.terminal_targets = None;
    host.tab_rename = None;
    host.settings = None;
}

/// A point inside the focused pane's text, away from the chrome around it.
fn pane_point(host: &HostState) -> (f64, f64) {
    let focused = host.mux.focused_id();
    let geom = host.mux.geom();
    let rect = host
        .mux
        .rects()
        .find_map(|(pane, rect)| (pane == focused).then_some(rect))
        .expect("a focused pane");
    let (x, y, width, height) = geom.pane_content_px(rect);
    ((x + width / 2) as f64, (y + height / 2) as f64)
}

fn device() -> winit::event::DeviceId {
    winit::event::DeviceId::dummy()
}

fn moved(at: (f64, f64)) -> WindowEvent {
    WindowEvent::CursorMoved {
        device_id: device(),
        position: PhysicalPosition::new(at.0, at.1),
    }
}

fn modifiers(state: ModifiersState) -> WindowEvent {
    WindowEvent::ModifiersChanged(state.into())
}

fn pointer_motion_and_leaving(app: &mut App, event_loop: &ActiveEventLoop, id: WindowId) {
    quiet(host(app, id));
    let at = pane_point(host(app, id));
    app.window_event(event_loop, id, moved(at));
    let h = host(app, id);
    assert_eq!(h.pointer_px, Some(at), "the pointer is where it moved");
    let focused = h.mux.focused_id();
    assert!(
        matches!(h.cursor_cell, Some((pane, _, _)) if pane == focused),
        "over the pane's text the pointer has a cell: {:?}",
        h.cursor_cell
    );

    app.window_event(
        event_loop,
        id,
        WindowEvent::CursorLeft {
            device_id: device(),
        },
    );
    let h = host(app, id);
    assert_eq!(h.pointer_px, None, "a pointer that left has no position");
    assert_eq!(h.cursor_cell, None);
    assert_eq!(h.last_app_mouse_cell, None);
}

fn modifier_chord_shows_the_footer(app: &mut App, event_loop: &ActiveEventLoop, id: WindowId) {
    let h = host(app, id);
    quiet(h);
    h.modifiers = ModifiersState::empty();
    h.footer_until = None;
    h.dirty = false;
    let before = Instant::now();
    app.window_event(
        event_loop,
        id,
        modifiers(ModifiersState::CONTROL | ModifiersState::SHIFT),
    );
    let h = host(app, id);
    assert!(h.modifiers.control_key() && h.modifiers.shift_key());
    assert!(
        h.footer_until.is_some_and(|until| until > before),
        "holding Ctrl+Shift shows the chord footer"
    );
    assert!(h.dirty, "the footer appearing repaints");

    h.dirty = false;
    app.window_event(event_loop, id, modifiers(ModifiersState::CONTROL));
    let h = host(app, id);
    assert!(h.modifiers.control_key() && !h.modifiers.shift_key());
    assert!(h.dirty, "the chord ending repaints");

    h.dirty = false;
    app.window_event(event_loop, id, modifiers(ModifiersState::ALT));
    let h = host(app, id);
    assert!(h.modifiers.alt_key() && !h.modifiers.control_key());
    assert!(!h.dirty, "a change that is not the chord does not repaint");
}

fn focus_loss_drops_held_state(app: &mut App, event_loop: &ActiveEventLoop, id: WindowId) {
    let h = host(app, id);
    quiet(h);
    open_command_palette(h, keybind::Action::CommandPalette);
    assert!(h.palette.is_some());
    h.modifiers = ModifiersState::CONTROL;
    h.left_button_down = true;
    h.suppress_left_release = true;
    h.window_focused = true;
    app.window_event(event_loop, id, WindowEvent::Focused(false));
    let h = host(app, id);
    assert!(!h.window_focused);
    assert!(
        h.modifiers.is_empty(),
        "a modifier held while focus left is dropped"
    );
    assert!(h.palette.is_none(), "the palette closes with the focus");
    assert!(
        !h.left_button_down,
        "a button held while focus left is dropped"
    );
    assert!(!h.suppress_left_release);

    h.dirty = false;
    app.window_event(event_loop, id, WindowEvent::Focused(true));
    let h = host(app, id);
    assert!(h.window_focused);
    assert!(h.dirty, "focus coming back repaints");
}

fn occlusion_is_recorded(app: &mut App, event_loop: &ActiveEventLoop, id: WindowId) {
    app.last_render_status = Some(Instant::now());
    app.window_event(event_loop, id, WindowEvent::Occluded(true));
    assert!(host(app, id).window_occluded);
    assert_eq!(
        app.last_render_status, None,
        "occlusion is published at once"
    );

    host(app, id).dirty = false;
    app.window_event(event_loop, id, WindowEvent::Occluded(false));
    let h = host(app, id);
    assert!(!h.window_occluded);
    assert!(h.dirty, "a window shown again repaints");
}

fn input_method_text(app: &mut App, event_loop: &ActiveEventLoop, id: WindowId) {
    let h = host(app, id);
    quiet(h);
    h.preedit = Preedit::default();
    app.window_event(
        event_loop,
        id,
        WindowEvent::Ime(Ime::Preedit("ka".into(), Some((2, 2)))),
    );
    assert_eq!(
        host(app, id).preedit.text,
        "ka",
        "a composition in progress is shown"
    );

    // With a tab name being edited, committed text goes into the name, not the terminal.
    let h = host(app, id);
    let index = h.mux.selected_tab_index();
    let window = h.mux.window_at_tab(index).unwrap();
    h.tab_rename = Some(TabRename {
        index,
        window,
        pane: None,
        buffer: "re".into(),
        selected: false,
    });
    app.window_event(event_loop, id, WindowEvent::Ime(Ime::Commit("view".into())));
    let h = host(app, id);
    assert_eq!(h.tab_rename.as_ref().unwrap().buffer, "review");
    assert!(h.preedit.text.is_empty(), "a commit ends the composition");
    h.tab_rename = None;
}

fn wheel_scrolls_the_history(app: &mut App, event_loop: &ActiveEventLoop, id: WindowId) {
    let h = host(app, id);
    quiet(h);
    let _ = h.emulator.feed(b"\x1b[?1049l");
    for _ in 0..h.emulator.screen().rows() + 20 {
        let _ = h.emulator.feed(b"history\r\n");
    }
    h.view_scroll = 0;
    let at = pane_point(h);
    app.window_event(event_loop, id, moved(at));
    let wheel = |y: f32| WindowEvent::MouseWheel {
        device_id: device(),
        delta: MouseScrollDelta::LineDelta(0.0, y),
        phase: winit::event::TouchPhase::Moved,
    };
    app.window_event(event_loop, id, wheel(2.0));
    let up = host(app, id).view_scroll;
    assert!(up > 0, "the wheel up scrolls back into the history");
    app.window_event(event_loop, id, wheel(-1.0));
    let down = host(app, id).view_scroll;
    assert!(
        down < up,
        "the wheel down scrolls toward the newest line ({up} -> {down})"
    );
    app.window_event(event_loop, id, wheel(-50.0));
    assert_eq!(host(app, id).view_scroll, 0, "and stops at the newest line");
}

fn closing_the_last_window_empties_the_app(
    app: &mut App,
    event_loop: &ActiveEventLoop,
    id: WindowId,
) {
    assert_eq!(app.windows.len(), 1);
    app.window_event(event_loop, id, WindowEvent::CloseRequested);
    assert!(app.windows.is_empty(), "the closed window is gone");
    assert!(
        event_loop.exiting(),
        "closing the last window ends the loop"
    );
}
