//! The window's event handlers, driven through `App::window_event` in a real window on a private
//! X display, as the platform would deliver the events. Each check sets up the state a handler
//! reads, sends one event, and asserts what the handler changed.

use super::*;
use winit::event::TouchPhase;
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
        mouse_buttons_over_the_pane(app, event_loop, id);
        an_open_palette_keeps_the_pointer(app, event_loop, id);
        resizing_refits_the_grid(app, event_loop, id);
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

/// A touch from finger `id`, at one point of the window.
fn finger(id: u64, phase: TouchPhase) -> winit::event::Touch {
    winit::event::Touch {
        device_id: winit::event::DeviceId::dummy(),
        phase,
        location: winit::dpi::PhysicalPosition::new(40.0, 40.0),
        force: None,
        id,
    }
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
    // A finger is down, and its lift will never come here.
    h.touch_tap.on_touch(&finger(7, TouchPhase::Started), 20.0);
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
    h.touch_tap.on_touch(&finger(8, TouchPhase::Started), 20.0);
    assert_eq!(
        h.touch_tap
            .on_touch(&finger(8, TouchPhase::Ended), 20.0)
            .len(),
        3,
        "a finger down when focus left is forgotten, so the next tap clicks"
    );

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

fn button(state: ElementState, button: MouseButton) -> WindowEvent {
    WindowEvent::MouseInput {
        device_id: device(),
        state,
        button,
    }
}

fn mouse_buttons_over_the_pane(app: &mut App, event_loop: &ActiveEventLoop, id: WindowId) {
    use ElementState::{Pressed, Released};
    let h = host(app, id);
    quiet(h);
    h.view_scroll = 0;
    let at = pane_point(h);
    app.window_event(event_loop, id, moved(at));

    // A left press over the text starts a selection; the release ends it.
    host(app, id).left_button_down = false;
    app.window_event(event_loop, id, button(Pressed, MouseButton::Left));
    assert!(
        host(app, id).left_button_down,
        "a left press over the text starts a selection"
    );
    app.window_event(event_loop, id, button(Released, MouseButton::Left));
    assert!(
        !host(app, id).left_button_down,
        "the release finishes the selection"
    );

    // A right click opens the pane's menu.
    app.window_event(event_loop, id, button(Pressed, MouseButton::Right));
    let h = host(app, id);
    let focused = h.mux.focused_id();
    assert!(
        matches!(h.context_menu_target, Some(ContextMenuTarget::Pane(pane)) if pane == focused),
        "a right click opens the menu for the pane under the pointer"
    );
    app.window_event(event_loop, id, button(Released, MouseButton::Right));
    quiet(host(app, id));

    // An app that tracks the mouse gets the button instead.
    let _ = host(app, id).emulator.feed(b"\x1b[?1000h");
    app.window_event(event_loop, id, button(Pressed, MouseButton::Left));
    let h = host(app, id);
    assert_eq!(
        h.app_mouse_button,
        Some(0),
        "the app is told the left button is down"
    );
    assert!(
        matches!(h.last_app_mouse_cell, Some((pane, _, _)) if pane == focused),
        "the report names the cell under the pointer"
    );
    assert!(!h.left_button_down, "the app's click does not select");
    app.window_event(event_loop, id, button(Released, MouseButton::Left));
    assert_eq!(host(app, id).app_mouse_button, None, "and that it came up");

    // Motion to the next cell is reported for that cell.
    let (pane, row, col) = host(app, id).last_app_mouse_cell.unwrap();
    let cell_w = host(app, id).font.cell_w as f64;
    app.window_event(event_loop, id, moved((at.0 + cell_w, at.1)));
    assert_eq!(
        host(app, id).last_app_mouse_cell,
        Some((pane, row, col + 1)),
        "the app is told about motion into the next cell"
    );
    app.window_event(event_loop, id, moved(at));
    let _ = host(app, id).emulator.feed(b"\x1b[?1000l");

    // In a full-screen program that does not track the mouse, a press does not select.
    let h = host(app, id);
    let _ = h.emulator.feed(b"\x1b[?1049h");
    h.left_button_down = true;
    app.window_event(event_loop, id, button(Pressed, MouseButton::Left));
    assert!(
        !host(app, id).left_button_down,
        "a press inside a full-screen program does not start a selection"
    );
    app.window_event(event_loop, id, button(Released, MouseButton::Left));
    let _ = host(app, id).emulator.feed(b"\x1b[?1049l");
}

fn an_open_palette_keeps_the_pointer(app: &mut App, event_loop: &ActiveEventLoop, id: WindowId) {
    use ElementState::{Pressed, Released};
    let h = host(app, id);
    quiet(h);
    let _ = h.emulator.feed(b"\x1b[?1049l");
    h.view_scroll = 3;
    h.left_button_down = false;
    open_command_palette(h, keybind::Action::CommandPalette);
    let at = pane_point(h);

    app.window_event(event_loop, id, moved(at));
    let h = host(app, id);
    assert_eq!(
        h.pointer_px,
        Some(at),
        "the pointer is tracked over the palette"
    );
    assert_eq!(
        h.cursor_cell, None,
        "no terminal cell is hovered while the palette is open"
    );

    app.window_event(
        event_loop,
        id,
        WindowEvent::MouseWheel {
            device_id: device(),
            delta: MouseScrollDelta::LineDelta(0.0, 2.0),
            phase: winit::event::TouchPhase::Moved,
        },
    );
    assert_eq!(
        host(app, id).view_scroll,
        3,
        "the wheel scrolls the palette, not the history"
    );

    app.window_event(event_loop, id, button(Pressed, MouseButton::Left));
    assert!(
        !host(app, id).left_button_down,
        "a press while the palette is open does not start a selection"
    );
    app.window_event(event_loop, id, button(Released, MouseButton::Left));

    app.window_event(
        event_loop,
        id,
        WindowEvent::CursorLeft {
            device_id: device(),
        },
    );
    assert_eq!(host(app, id).pointer_px, None, "leaving clears the pointer");
    let h = host(app, id);
    h.view_scroll = 0;
    quiet(h);
}

fn resizing_refits_the_grid(app: &mut App, event_loop: &ActiveEventLoop, id: WindowId) {
    let h = host(app, id);
    let before = h.emulator.screen().columns();
    let size = h.window.inner_size();
    let wider = PhysicalSize::new(size.width + 20 * h.font.cell_w as u32, size.height);
    app.window_event(event_loop, id, WindowEvent::Resized(wider));
    let after = host(app, id).emulator.screen().columns();
    assert!(
        after > before,
        "a wider window gives the terminal more columns ({before} -> {after})"
    );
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

/// One real key press and what it must change. `setup` puts the window in the state the key
/// is aimed at; the step passes once `done` holds.
struct KeyStep {
    name: &'static str,
    keys: &'static [&'static str],
    setup: fn(&mut HostState),
    done: fn(&HostState) -> bool,
}

fn screen_text(host: &HostState) -> String {
    let screen = host.emulator.screen();
    screen.extract_text(prismattyc_core::CellRange {
        start_row: 0,
        start_col: 0,
        end_row: screen.rows() - 1,
        end_col: screen.columns() - 1,
    })
}

/// A key for each stage of the key handler, in the order it tries them: the modifiers, a dialog
/// that owns the keyboard, a panel, a menu, an open editor, a bound action, and the terminal.
fn key_steps() -> Vec<KeyStep> {
    vec![
        KeyStep {
            name: "typing reaches the terminal",
            keys: &["type", "kbd"],
            setup: quiet,
            done: |host| screen_text(host).contains("kbd"),
        },
        KeyStep {
            name: "holding Ctrl+Shift shows the chord footer",
            keys: &["key", "ctrl+shift"],
            setup: |host| {
                quiet(host);
                host.footer_until = None;
            },
            done: |host| host.footer_until.is_some(),
        },
        KeyStep {
            name: "Escape closes the session prompt",
            keys: &["key", "Escape"],
            setup: |host| {
                quiet(host);
                session_prompt::create_pane(host, None);
                assert!(host.session_prompt.is_some());
            },
            done: |host| host.session_prompt.is_none(),
        },
        KeyStep {
            name: "Escape closes the tab overview",
            keys: &["key", "Escape"],
            setup: |host| {
                quiet(host);
                tab_overview::toggle(host);
                assert!(tab_overview::is_open(host));
            },
            done: |host| !tab_overview::is_open(host),
        },
        KeyStep {
            name: "Down moves into the settings rows",
            keys: &["key", "Down"],
            setup: |host| {
                quiet(host);
                settings::open(host);
                assert_eq!(
                    host.settings.as_ref().map(|panel| panel.selected()),
                    Some(0)
                );
            },
            done: |host| {
                host.settings
                    .as_ref()
                    .is_some_and(|panel| panel.selected() > 0)
            },
        },
        KeyStep {
            name: "Escape closes a pane's menu",
            keys: &["key", "Escape"],
            setup: |host| {
                quiet(host);
                let pane = host.mux.focused_id();
                open_context_menu(host, ContextMenuTarget::Pane(pane));
                assert!(host.context_menu.is_some());
            },
            done: |host| host.context_menu.is_none(),
        },
        KeyStep {
            name: "a letter goes into the tab name being edited",
            keys: &["type", "x"],
            setup: |host| {
                quiet(host);
                let index = host.mux.selected_tab_index();
                let window = host.mux.window_at_tab(index).unwrap();
                host.tab_rename = Some(TabRename {
                    index,
                    window,
                    pane: None,
                    buffer: "ta".into(),
                    selected: false,
                });
            },
            done: |host| {
                host.tab_rename
                    .as_ref()
                    .is_some_and(|edit| edit.buffer == "tax")
            },
        },
        KeyStep {
            name: "the split binding asks what to run in the new pane",
            keys: &["key", "ctrl+shift+e"],
            setup: quiet,
            done: |host| host.session_prompt.is_some(),
        },
    ]
}

#[test]
fn real_keys_reach_each_stage_of_the_key_handler() {
    use std::process::{Command, Stdio};
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    const TEST: &str = "window_events_tests::real_keys_reach_each_stage_of_the_key_handler";
    const PER_STEP: Duration = Duration::from_secs(4);
    if std::env::var_os(CHILD_ENV).is_none() {
        render_window_tests::run_in_private_display(TEST);
        return;
    }
    fn xdotool(args: &[&str]) -> bool {
        prismattyc_process::status(Command::new("xdotool").args(args).stdout(Stdio::null()))
            .expect("xdotool is installed on the test image")
            .success()
    }
    fn x11_window_id(window: &Window) -> String {
        match window.window_handle().unwrap().as_raw() {
            RawWindowHandle::Xlib(handle) => handle.window.to_string(),
            RawWindowHandle::Xcb(handle) => handle.window.get().to_string(),
            other => panic!("not an X11 window: {other:?}"),
        }
    }
    struct Proof {
        app: App,
        id: Option<WindowId>,
        steps: Vec<KeyStep>,
        index: usize,
        sent_at: Option<Instant>,
        completed: bool,
    }
    impl ApplicationHandler<UserAction> for Proof {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            self.id = Some(self.app.open_window(event_loop, false).unwrap());
        }

        fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
            self.app.window_event(event_loop, id, event);
        }

        fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
            self.app.about_to_wait(event_loop);
            event_loop.set_control_flow(ControlFlow::Poll);
            let Some(id) = self.id else {
                return;
            };
            let Some(host) = self.app.windows.get_mut(&id) else {
                return;
            };
            let step = &self.steps[self.index];
            match self.sent_at {
                None => {
                    (step.setup)(host);
                    assert!(
                        !(step.done)(host),
                        "{}: already true before the key",
                        step.name
                    );
                    let window = x11_window_id(&host.window);
                    // Typed through the X server's test extension to the focused window,
                    // so the server's modifier state goes with the key.
                    if xdotool(&["windowfocus", "--sync", &window]) && xdotool(step.keys) {
                        self.sent_at = Some(Instant::now());
                    }
                }
                Some(sent) => {
                    if (step.done)(host) {
                        eprintln!("key stages: {}", step.name);
                        self.index += 1;
                        self.sent_at = None;
                        if self.index == self.steps.len() {
                            self.completed = true;
                            self.app.windows.clear();
                            event_loop.exit();
                        }
                    } else if sent.elapsed() > PER_STEP {
                        panic!("{}: nothing changed after {:?}", step.name, step.keys);
                    }
                }
            }
        }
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
        id: None,
        steps: key_steps(),
        index: 0,
        sent_at: None,
        completed: false,
    };
    event_loop.run_app(&mut proof).unwrap();
    assert!(proof.completed, "every key step ran");
    std::fs::write(
        std::env::var_os(render_window_tests::RESULT_ENV).unwrap(),
        b"complete",
    )
    .unwrap();
}
