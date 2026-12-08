//! Behavior of the three host input functions above the CRAP floor:
//! `apply_transparency_live`, `handle_rail_click`, and `dispatch_action`.

use super::*;
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use winit::platform::x11::EventLoopBuilderExtX11;

const CHILD_ENV: &str = "PRISMATTYC_RENDER_TEST_CHILD";

#[test]
fn routes_transparency_rail_clicks_and_actions() {
    if std::env::var_os(CHILD_ENV).is_some() {
        exercise_in_window(false);
        std::fs::write(
            std::env::var_os(render_window_tests::RESULT_ENV).unwrap(),
            b"complete",
        )
        .unwrap();
        return;
    }
    render_window_tests::run_in_private_display(
        "input_routing_tests::routes_transparency_rail_clicks_and_actions",
    );
}

#[test]
fn full_settings_keep_update_layout_and_messages_menus_available() {
    if std::env::var_os(CHILD_ENV).is_some() {
        exercise_in_window(true);
        std::fs::write(
            std::env::var_os(render_window_tests::RESULT_ENV).unwrap(),
            b"complete",
        )
        .unwrap();
        return;
    }
    render_window_tests::run_in_private_display(
        "input_routing_tests::full_settings_keep_update_layout_and_messages_menus_available",
    );
}

fn exercise_in_window(full_settings: bool) {
    struct Proof {
        app: App,
        done: bool,
        full_settings: bool,
    }
    impl ApplicationHandler<UserAction> for Proof {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            let id = self.app.open_window(event_loop, false).unwrap();
            let host = self.app.windows.get_mut(&id).unwrap();
            if self.full_settings {
                verify_full_settings_menus(host);
            } else {
                verify_transparency(host);
                verify_rail(host);
                verify_dispatch(host);
                verify_tab_overview(host);
                verify_space_command_completions(host);
                verify_server_card_pointer(&mut self.app, event_loop, id);
            }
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
        done: false,
        full_settings,
    };
    event_loop.run_app(&mut proof).unwrap();
    assert!(proof.done, "the event loop must run the input assertions");
}

fn verify_server_card_pointer(app: &mut App, event_loop: &ActiveEventLoop, id: WindowId) {
    let host = app.windows.get_mut(&id).unwrap();
    quiet(host);
    host.server_card_shown = true;
    host.server_card_buttons = [
        graphite::Rect::new(10, 10, 20, 20),
        graphite::Rect::new(40, 10, 20, 20),
    ];

    for (x, expected) in [
        (20.0, server_state::CardAction::Start),
        (50.0, server_state::CardAction::LocalShell),
    ] {
        let host = app.windows.get_mut(&id).unwrap();
        host.pointer_px = Some((x, 20.0));
        app.window_event(event_loop, id, left_press());
        assert_eq!(
            app.windows.get_mut(&id).unwrap().server_card_request.take(),
            Some(expected)
        );
    }

    for (action, overlay) in [
        (keybind::Action::CommandPalette, "palette"),
        (keybind::Action::UpdateRestart, "space panel"),
    ] {
        let host = app.windows.get_mut(&id).unwrap();
        quiet(host);
        assert_eq!(dispatch(host, action), Dispatch::Handled);
        assert_eq!(open_modal(host), Some(overlay));
        for x in [20.0, 50.0] {
            app.windows.get_mut(&id).unwrap().pointer_px = Some((x, 20.0));
            app.window_event(event_loop, id, left_press());
            assert_eq!(
                app.windows.get(&id).unwrap().server_card_request,
                None,
                "clicks on the card must yield to the {overlay}"
            );
        }
    }
}

fn left_press() -> WindowEvent {
    WindowEvent::MouseInput {
        device_id: winit::event::DeviceId::dummy(),
        state: ElementState::Pressed,
        button: MouseButton::Left,
    }
}

fn verify_full_settings_menus(host: &mut HostState) {
    std::fs::write(config::config_path(), "settings_panel = true\n").unwrap();
    host.spacing.chrome_style = config::ChromeStyle::Graphite;
    for (action, header) in [
        (keybind::Action::UpdateRestart, "UPDATE AND RESTART"),
        (keybind::Action::ChromeLayout, "LAYOUT"),
        (keybind::Action::RecentMessages, "RECENT MESSAGES"),
    ] {
        quiet(host);
        host.settings = None;
        assert_eq!(dispatch(host, action), Dispatch::Handled);
        assert_eq!(panel_header(host).as_deref(), Some(header));
        assert!(
            host.settings.is_none(),
            "the requested menu must stay visible"
        );
    }
    quiet(host);
    space_panel::update_page(host, "Checking for updates.", &[]);
    let (header, rows) = space_panel::rows(host).unwrap();
    assert_eq!(header, "UPDATE AND RESTART");
    assert_eq!(rows[0].name, "Checking for updates.");

    quiet(host);
    assert_eq!(
        dispatch(host, keybind::Action::SpaceSettings),
        Dispatch::Handled
    );
    assert!(
        host.settings.is_some(),
        "Settings must retain its full editor"
    );
    assert_eq!(
        host.settings.as_ref().unwrap().rows().0,
        "SETTINGS — Spaces (4 / 14)",
        "space_settings must deep-link directly to the Spaces section"
    );
    assert!(host.space_panel.is_none());

    // Restart now asks for one confirm. It does not open the full review.
    quiet(host);
    settings::open_plugins(host);
    settings::follow_up(host);
    assert!(host.settings.is_some(), "nothing chosen yet");
    settings::choose_plugin_restart(host);
    settings::follow_up(host);
    assert!(host.settings.is_none());
    assert!(
        host.space_panel.is_none(),
        "Restart now skips the maintenance review"
    );
    assert!(
        matches!(
            host.toast_update_action,
            Some(update_flow::Action::StartOneConfirm)
        ),
        "Restart now confirms Save and restart with the sessions listed"
    );
}

fn verify_space_command_completions(host: &mut HostState) {
    use space_client::{CommandJob, Operation};
    let dir = std::env::temp_dir().join(format!("space-completion-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let saved = prismattyc_mux::SavedSpace {
        version: prismattyc_mux::OWNED_SPACE_VERSION,
        id: Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into()),
        created_at_unix_ms: Some(1),
        saved_at_unix: 1,
        sessions: Vec::new(),
        tabs: Vec::new(),
        active_tab: 0,
        focused_session: None,
    };
    prismattyc_mux::save_space(&dir, "renamed-a", &saved).unwrap();
    let job = |operation, epoch| CommandJob {
        pmux: PathBuf::from("unused-in-completion"),
        dir: dir.clone(),
        operation,
        current: Some("a".into()),
        owner: Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into()),
        epoch,
    };
    host.space_epoch = 20;
    host.mux.space_id = Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into());
    host.space_rail.current = Some("b".into());
    host.space_command_pending = true;
    assert_eq!(
        space_commands::submit(host, Operation::Delete { name: "b".into() }),
        Err("another Space operation is still running".into())
    );
    space_commands::complete(
        host,
        job(
            Operation::Rename {
                old: "a".into(),
                new: "renamed-a".into(),
            },
            19,
        ),
        Ok(()),
        space_rail::Directory::read(&dir),
        Some(("renamed-a".into(), saved.clone())),
    );
    assert_eq!(host.space_rail.current.as_deref(), Some("b"));
    assert_eq!(
        host.mux.space_id.as_deref(),
        Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
    );
    assert_eq!(host.space_rail.names, ["renamed-a"]);
    assert!(!host.space_command_pending);

    host.mux.space_id = Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into());
    host.space_rail.current = Some("a".into());
    host.space_command_pending = true;
    space_commands::complete(
        host,
        job(
            Operation::Rename {
                old: "a".into(),
                new: "renamed-a".into(),
            },
            20,
        ),
        Ok(()),
        space_rail::Directory::read(&dir),
        Some(("renamed-a".into(), saved)),
    );
    assert_eq!(host.space_rail.current.as_deref(), Some("renamed-a"));

    let undo = dir.join("undo.json");
    host.space_polish.undo = Some(undo.clone());
    host.observed_space_sessions
        .insert("keep-this-session".into());
    // Same owner after leaving and returning is a different visit.
    space_commands::complete(
        host,
        job(Operation::Undo { path: undo.clone() }, 19),
        Ok(()),
        space_rail::Directory::read(&dir),
        None,
    );
    assert_eq!(host.space_polish.undo.as_ref(), Some(&undo));
    assert!(host.observed_space_sessions.contains("keep-this-session"));
    space_commands::complete(
        host,
        job(Operation::Undo { path: undo }, 20),
        Ok(()),
        space_rail::Directory::read(&dir),
        None,
    );
    assert!(host.space_polish.undo.is_none());
    assert!(host.observed_space_sessions.is_empty());

    host.space_command_pending = true;
    space_commands::complete(
        host,
        job(
            Operation::Rename {
                old: "renamed-a".into(),
                new: "failed".into(),
            },
            20,
        ),
        Err("fixture failure".into()),
        space_rail::Directory::read(&dir),
        None,
    );
    assert_eq!(host.space_rail.current.as_deref(), Some("renamed-a"));
    assert!(!host.space_command_pending);
    assert_eq!(
        host.status_history.newest_first().next().unwrap().text,
        "Could not rename: fixture failure"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

fn values_at(window: f32, chrome: f32, follows: bool) -> transparency::Values {
    transparency::Values {
        window_opacity: window,
        chrome_opacity: chrome,
        chrome_follows: follows,
        window_blur: false,
        pane_opacity_active: 0.91,
        pane_opacity_inactive: 0.82,
        background_image: None,
        background_opacity: 0.4,
        background_blur_px: 3,
    }
}

fn verify_transparency(host: &mut HostState) {
    let before_window = host.window_alpha;
    let before_chrome = host.chrome_alpha;
    host.dirty = false;
    apply_transparency_live(host, &values_at(1.0, 1.0, true), &[]);
    assert!(host.dirty, "a live apply always repaints");
    assert_eq!(host.window_alpha, before_window);
    assert_eq!(host.chrome_alpha, before_chrome);

    host.pane_opacity_active = 1.0;
    host.pane_opacity_inactive = 1.0;
    host.background = Some(BgCache {
        w: 1,
        h: 1,
        px: vec![7],
    });
    apply_transparency_live(
        host,
        &values_at(1.0, 1.0, true),
        &[
            transparency::Write::PaneActive(0.91),
            transparency::Write::PaneInactive(0.82),
        ],
    );
    assert_eq!(host.pane_opacity_active, 0.91);
    assert_eq!(host.pane_opacity_inactive, 0.82);
    assert!(
        host.background.is_some(),
        "pane opacity leaves the background cache alone"
    );

    apply_transparency_live(
        host,
        &values_at(1.0, 1.0, true),
        &[
            transparency::Write::ImageOpacity(0.4),
            transparency::Write::ImageBlur(3),
        ],
    );
    assert_eq!(host.background_opacity, 0.4);
    assert_eq!(host.background_blur_px, 3);
    assert!(host.background.is_none(), "image look drops the cache");

    let path = std::env::temp_dir().join(format!("crap-bg-{}", std::process::id()));
    std::fs::write(&path, b"not-a-real-png").unwrap();
    let mut with_image = values_at(1.0, 1.0, true);
    with_image.background_image = Some(path.display().to_string());
    apply_transparency_live(
        host,
        &with_image,
        &[transparency::Write::BackgroundImage(Some(
            path.display().to_string(),
        ))],
    );
    assert_eq!(
        host.background_png.as_deref(),
        Some(b"not-a-real-png".as_slice())
    );
    let _ = std::fs::remove_file(&path);

    with_image.background_image = Some("/no/such/crap-background.png".into());
    apply_transparency_live(
        host,
        &with_image,
        &[transparency::Write::BackgroundImage(Some(
            "/no/such/crap-background.png".into(),
        ))],
    );
    assert!(
        host.background_png.is_none(),
        "a missing image clears the bytes"
    );

    apply_transparency_live(
        host,
        &values_at(1.0, 1.0, true),
        &[transparency::Write::BackgroundImage(None)],
    );
    assert!(host.background_png.is_none());

    host.alpha_visual = true;
    host.background = Some(BgCache {
        w: 1,
        h: 1,
        px: vec![9],
    });
    apply_transparency_live(
        host,
        &values_at(0.5, 0.25, true),
        &[transparency::Write::WindowOpacity(0.5)],
    );
    assert_eq!(host.window_alpha, opacity_to_alpha(0.5));
    assert_eq!(
        host.chrome_alpha,
        opacity_to_alpha(0.5),
        "chrome follows the window when the key is absent"
    );
    assert!(host.background.is_none());

    host.background = Some(BgCache {
        w: 1,
        h: 1,
        px: vec![9],
    });
    apply_transparency_live(
        host,
        &values_at(0.5, 0.25, false),
        &[transparency::Write::ChromeOpacity(Some(0.25))],
    );
    assert_eq!(host.window_alpha, opacity_to_alpha(0.5));
    assert_eq!(host.chrome_alpha, opacity_to_alpha(0.25));
    assert!(host.background.is_none());

    host.alpha_visual = false;
    host.window_alpha = 200;
    host.chrome_alpha = 180;
    apply_transparency_live(
        host,
        &values_at(0.4, 0.4, true),
        &[transparency::Write::WindowOpacity(0.4)],
    );
    assert_eq!(
        host.window_alpha, 200,
        "no alpha visual keeps the old bytes"
    );
    assert_eq!(host.chrome_alpha, 180);

    host.window_alpha = 200;
    apply_transparency_live(
        host,
        &values_at(1.0, 1.0, true),
        &[transparency::Write::WindowOpacity(1.0)],
    );
    assert_eq!(host.window_alpha, 200);

    apply_transparency_live(
        host,
        &values_at(1.0, 1.0, true),
        &[transparency::Write::WindowBlur(true)],
    );
    assert!(host.dirty);
}

fn show_rail(host: &mut HostState, side: space_rail::RailSide, graphite: bool) {
    host.spacing.layout = config::LayoutMode::Bars;
    host.spacing.space_rail = side;
    host.spacing.chrome_style = if graphite {
        config::ChromeStyle::Graphite
    } else {
        config::ChromeStyle::Classic
    };
    App::refit_geom(host, host.window.inner_size(), Some("input rail"));
}

fn rail_layout(host: &HostState) -> space_rail::RailLayout {
    let size = host.window.inner_size();
    host.space_rail
        .layout(
            host.mux.geom(),
            size.width as usize,
            size.height as usize,
            host.spacing.space_rail_pane_names,
        )
        .unwrap_or_else(|| {
            panic!(
                "rail {:?} did not lay out at {}x{}",
                host.mux.geom().rail_side,
                size.width,
                size.height
            )
        })
}

fn click(host: &mut HostState, at: (f64, f64), button: MouseButton) -> bool {
    host.pointer_px = Some(at);
    handle_rail_click(host, button)
}

fn body_point(layout: &space_rail::RailLayout, index: usize, n: usize) -> (f64, f64) {
    let (x, y, w, h) = layout
        .chip_bounds(index, n)
        .unwrap_or_else(|| panic!("chip {index} of {n}"));
    let right = layout.close_left(x, w).unwrap_or(x + w);
    let px = x + (right.saturating_sub(x) / 2).max(1) - 1;
    ((px.min(x + w - 1)) as f64, (y + h / 2) as f64)
}

fn close_point(layout: &space_rail::RailLayout, index: usize, n: usize) -> (f64, f64) {
    let (x, y, w, h) = layout.chip_bounds(index, n).unwrap();
    let left = layout
        .close_left(x, w)
        .unwrap_or_else(|| panic!("chip {index} has no close"));
    ((left + 1) as f64, (y + h / 2) as f64)
}

fn expect_hit(
    layout: &space_rail::RailLayout,
    at: (f64, f64),
    n: usize,
    want: space_rail::RailHit,
) {
    let hit = layout.hit(at.0 as usize, at.1 as usize, n);
    assert_eq!(hit, Some(want), "pixel {at:?} n={n}");
}

fn verify_rail(host: &mut HostState) {
    host.spacing.layout = config::LayoutMode::Sidebar;
    host.pointer_px = Some((4.0, 4.0));
    host.space_rail.confirm = None;
    assert!(
        !handle_rail_click(host, MouseButton::Left),
        "sidebar mode does not use the bar rail"
    );
    assert!(host.space_rail.confirm.is_none());

    show_rail(host, space_rail::RailSide::Off, false);
    host.pointer_px = Some((4.0, 4.0));
    assert!(!handle_rail_click(host, MouseButton::Left));

    show_rail(host, space_rail::RailSide::Bottom, false);
    host.space_rail.names = vec!["alpha".into(), "beta".into()];
    host.space_rail.set_current(Some("alpha".into()));
    host.space_rail.destinations.clear();
    for pointer in [None, Some((f64::NAN, 1.0)), Some((-1.0, 4.0))] {
        host.pointer_px = pointer;
        assert!(!handle_rail_click(host, MouseButton::Left));
    }

    host.space_rail.focus_rail();
    assert!(host.space_rail.is_active());
    let layout = rail_layout(host);
    let outside = (layout.x as f64 + layout.w as f64 + 3.0, layout.y as f64);
    assert!(layout
        .hit(outside.0 as usize, outside.1 as usize, 2)
        .is_none());
    assert!(!click(host, outside, MouseButton::Left));
    assert!(!host.space_rail.is_active(), "a miss leaves keyboard focus");

    let n = host.space_rail.names.len();
    let layout = rail_layout(host);
    let current_close = close_point(&layout, 0, n);
    expect_hit(
        &layout,
        current_close,
        n,
        space_rail::RailHit::Chip {
            index: 0,
            close: true,
        },
    );
    assert!(click(host, current_close, MouseButton::Left));
    assert_eq!(host.space_rail.focus, Some(0));
    assert!(
        host.space_rail.confirm.is_none(),
        "the current chip's marker is not a delete"
    );

    let other_close = close_point(&layout, 1, n);
    expect_hit(
        &layout,
        other_close,
        n,
        space_rail::RailHit::Chip {
            index: 1,
            close: true,
        },
    );
    assert!(click(host, other_close, MouseButton::Left));
    assert_eq!(host.space_rail.confirm, Some(1));

    assert!(click(host, other_close, MouseButton::Left));
    assert!(
        host.space_rail.confirm.is_none(),
        "the second close confirms the delete"
    );

    host.space_rail.names = vec!["alpha".into(), "beta".into()];
    host.space_rail.set_current(Some("alpha".into()));
    host.space_rail.begin_rename(0);
    let layout = rail_layout(host);
    let editing = body_point(&layout, 0, 2);
    expect_hit(
        &layout,
        editing,
        2,
        space_rail::RailHit::Chip {
            index: 0,
            close: false,
        },
    );
    assert!(click(host, editing, MouseButton::Left));
    assert_eq!(
        host.space_rail.edit.as_ref().map(|edit| edit.target),
        Some(Some(0))
    );

    host.space_rail.leave();
    let body = body_point(&rail_layout(host), 0, 2);
    assert!(click(host, body, MouseButton::Left));
    assert!(
        toast_text(host).contains("alpha is the current space"),
        "opening the current chip reports that, got {}",
        toast_text(host)
    );

    let beta = body_point(&rail_layout(host), 1, 2);
    assert!(click(host, beta, MouseButton::Left));
    assert!(
        toast_text(host).contains("opening space beta"),
        "got {}",
        toast_text(host)
    );

    host.space_rail.names = (0..24).map(|i| format!("space-{i}-long")).collect();
    host.space_rail.set_current(Some("space-0-long".into()));
    host.space_rail.destinations.clear();
    let layout = rail_layout(host);
    let n = host.space_rail.names.len();
    assert!(layout.overflow, "a crowded bottom rail shows More");
    let (x, y, w, h) = layout.chip_bounds(n + 1, n).expect("overflow chip");
    let more = ((x + w / 2) as f64, (y + h / 2) as f64);
    expect_hit(&layout, more, n, space_rail::RailHit::Overflow);
    host.space_picker = None;
    assert!(click(host, more, MouseButton::Left));
    assert_eq!(
        host.space_picker.as_ref().map(|picker| picker.kind),
        Some(palette::SpacePickerKind::Open)
    );

    host.space_picker = None;
    let (x, y, _, h) = layout.chip_bounds(n, n).expect("plus");
    let plus = (x as f64 + 1.0, (y + h / 2) as f64);
    expect_hit(&layout, plus, n, space_rail::RailHit::Plus);
    host.space_rail.begin_new();
    assert!(click(host, plus, MouseButton::Left));
    assert_eq!(
        host.space_rail.edit.as_ref().map(|edit| edit.target),
        Some(None)
    );
    host.space_rail.leave();
    assert!(click(host, plus, MouseButton::Left));
    assert_eq!(
        host.space_rail.edit.as_ref().map(|edit| edit.target),
        Some(None)
    );
    assert!(host.dirty);

    let empty = empty_point(&layout, n);
    host.space_panel = None;
    host.settings = None;
    assert!(click(host, empty, MouseButton::Right));
    assert!(
        host.settings.is_some(),
        "right-clicking the space rail opens Full Settings by default"
    );
    host.settings = None;
    host.context_menu = None;

    host.space_rail.names = vec!["alpha".into(), "beta".into()];
    host.space_rail.set_current(Some("alpha".into()));
    host.space_rail.leave();
    install_remote(host);
    show_rail(host, space_rail::RailSide::Bottom, false);
    let layout = rail_layout(host);
    let n = host.space_rail.names.len();
    let (x, y, _, h) = layout.dest_bounds(0, n).expect("destination chip");
    let dest = ((x + 1) as f64, (y + h / 2) as f64);
    expect_hit(&layout, dest, n, space_rail::RailHit::Destination(0));
    host.space_picker = None;
    assert!(click(host, dest, MouseButton::Left));
    assert_eq!(
        host.space_picker.as_ref().map(|picker| picker.kind),
        Some(palette::SpacePickerKind::Remote)
    );
    assert!(host.remote_open.is_some());

    let layout = rail_layout(host);
    let chip = body_point(&layout, 1, n);
    host.context_menu = None;
    assert!(click(host, chip, MouseButton::Right));
    assert!(matches!(
        host.context_menu_target,
        Some(ContextMenuTarget::SpaceChip(1))
    ));

    host.space_rail.leave();
    assert!(click(host, chip, MouseButton::Middle));
    assert_eq!(host.space_rail.confirm, Some(1));
    assert!(click(host, chip, MouseButton::Other(8)));
    assert!(
        host.space_rail.confirm.is_none() && host.space_rail.edit.is_none(),
        "any other button dismisses confirm"
    );
    assert!(click(
        host,
        empty_point(&rail_layout(host), n),
        MouseButton::Other(8)
    ));
    assert!(host.space_rail.confirm.is_none());

    show_rail(host, space_rail::RailSide::Left, true);
    host.space_rail.names = (0..40).map(|i| format!("side-{i}")).collect();
    host.space_rail.set_current(Some("side-0".into()));
    host.space_rail.destinations.clear();
    host.space_rail.leave();
    let layout = rail_layout(host);
    let thumb = layout.thumb.expect("a long side list has a thumb");
    let at = (
        (thumb.0 + thumb.2 / 2) as f64,
        (thumb.1 + thumb.3 / 2) as f64,
    );
    let n = host.space_rail.names.len();
    expect_hit(&layout, at, n, space_rail::RailHit::Thumb);
    host.rail_thumb_drag = None;
    assert!(click(host, at, MouseButton::Left));
    assert_eq!(
        host.rail_thumb_drag.map(|(_, scroll)| scroll),
        Some(host.space_rail.side_scroll())
    );

    let chip = body_point(&layout, 0, n);
    host.context_menu = None;
    assert!(click(host, chip, MouseButton::Right));
    assert!(
        matches!(
            host.context_menu_target,
            Some(ContextMenuTarget::RailSpace(0))
        ),
        "a side rail opens the rail menu, got {:?}",
        host.context_menu_target
    );
}

fn empty_point(layout: &space_rail::RailLayout, n: usize) -> (f64, f64) {
    for y in layout.y..layout.y + layout.h {
        for x in layout.x..layout.x + layout.w {
            if layout.hit(x, y, n) == Some(space_rail::RailHit::Empty) {
                return (x as f64, y as f64);
            }
        }
    }
    panic!("rail has no empty pixel");
}

fn install_remote(host: &mut HostState) {
    use prismattyc_mux::remote_catalog::{DestinationId, SshAlias, SshDestination};
    let dest = SshDestination {
        id: DestinationId::from_str("lab").unwrap(),
        label: "lab".into(),
        ssh_alias: SshAlias::from_str("lab").unwrap(),
    };
    let remote = remote_rail::RemoteRail::with_fetcher(
        vec![dest],
        remote_catalog::CatalogFetcher::with_launcher(
            Arc::new(|_| std::process::Command::new("/bin/true")),
            Arc::new(|| {}),
            Duration::from_secs(1),
        ),
    );
    host.space_rail.destinations = remote.views(None);
    *host.remote.borrow_mut() = remote;
}

fn clear_toasts(host: &mut HostState) {
    host.status_history = status_toasts::History::default();
}

fn divider_axes(host: &HostState) -> Vec<prismattyc_mux::Axis> {
    host.mux
        .dividers()
        .into_iter()
        .map(|divider| divider.axis)
        .collect()
}

fn axis_count(axes: &[prismattyc_mux::Axis], axis: prismattyc_mux::Axis) -> usize {
    axes.iter().filter(|item| **item == axis).count()
}

/// A blank split adds one pane on `axis` and leaves no naming prompt.
fn expect_blank_split(host: &mut HostState, action: keybind::Action, axis: prismattyc_mux::Axis) {
    host.session_prompt = None;
    let panes = host.mux.active_pane_count();
    let before = divider_axes(host);
    assert_eq!(dispatch(host, action), Dispatch::Handled);
    assert!(
        host.session_prompt.is_none(),
        "a blank split does not keep a naming prompt"
    );
    assert_eq!(host.mux.active_pane_count(), panes + 1);
    assert_eq!(
        axis_count(&divider_axes(host), axis),
        axis_count(&before, axis) + 1,
        "the new blank split is {axis:?}"
    );
}

/// A named tab or split either opens on `axis` or records this attempt's pmux error.
fn expect_named_terminal(
    host: &mut HostState,
    action: keybind::Action,
    axis: Option<prismattyc_mux::Axis>,
) {
    host.session_prompt = None;
    let panes = host.mux.active_pane_count();
    let tabs = host.mux.tab_count();
    let before = divider_axes(host);
    assert_eq!(dispatch(host, action), Dispatch::Handled);
    let grew = match axis {
        Some(_) => host.mux.active_pane_count() > panes,
        None => host.mux.tab_count() > tabs,
    };
    if grew {
        assert!(
            host.session_prompt.is_none(),
            "a created terminal closes the naming prompt"
        );
        if let Some(axis) = axis {
            assert_eq!(
                axis_count(&divider_axes(host), axis),
                axis_count(&before, axis) + 1,
                "the new named split is {axis:?}"
            );
        }
        return;
    }
    let error = host
        .session_prompt
        .as_ref()
        .and_then(|prompt| prompt.error.clone());
    assert_eq!(
        error.as_deref(),
        Some("current Space ownership is unresolved"),
        "a named terminal in an unresolved space reports that"
    );
    assert_eq!(host.mux.active_pane_count(), panes);
    assert_eq!(host.mux.tab_count(), tabs);
}

fn toast_text(host: &HostState) -> String {
    status_toasts::rows(&host.status_history, Instant::now())
        .into_iter()
        .map(|(text, _)| text)
        .collect::<Vec<_>>()
        .join("\n")
}

fn panel_header(host: &HostState) -> Option<String> {
    space_panel::rows(host).map(|(header, _)| header)
}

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
}

/// The overview opens over the tabs without resizing a pane, lists every tab
/// and the other Spaces, and Enter brings the chosen tab to the front.
fn verify_tab_overview(host: &mut HostState) {
    use keybind::Action as A;
    quiet(host);
    host.tab_overview = None;
    while host.mux.tab_count() < 3 {
        assert_eq!(dispatch(host, A::NewBlankTab), Dispatch::Handled);
    }
    host.space_rail.names = vec!["alpha".into(), "beta".into()];
    host.space_rail.set_current(Some("alpha".into()));
    let tabs = host.mux.tab_count();
    let front = host.mux.selected_tab_index();
    let rects: Vec<_> = host.mux.rects().collect();

    assert_eq!(dispatch(host, A::TabOverview), Dispatch::Handled);
    let status = host
        .tab_overview
        .as_ref()
        .expect("the overview opens")
        .status();
    let cards = status["cards"].as_array().unwrap();
    let kinds: Vec<_> = cards
        .iter()
        .map(|card| card["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds.iter().filter(|kind| **kind == "tab").count(), tabs);
    let spaces: Vec<_> = cards
        .iter()
        .filter(|card| card["kind"] == "space")
        .map(|card| card["title"].as_str().unwrap())
        .collect();
    assert_eq!(
        spaces,
        vec!["beta"],
        "only Spaces without a live view get name cards"
    );
    let selected = status["selected"].as_u64().unwrap() as usize;
    assert_eq!(selected, front, "the overview opens on the tab in front");
    assert_eq!(cards[selected]["current"], true);
    assert_eq!(open_modal(host), Some("tab overview"));
    assert_eq!(
        host.mux.rects().collect::<Vec<_>>(),
        rects,
        "opening resizes no pane"
    );

    let size = host.window.inner_size();
    let (w, h) = (size.width as usize, size.height as usize);
    let mut frame = vec![0u32; w * h];
    tab_overview::paint(host, &mut frame, w, h);
    assert!(frame.iter().any(|px| *px != 0), "the overview paints");
    assert_eq!(
        host.mux.rects().collect::<Vec<_>>(),
        rects,
        "painting resizes no pane"
    );

    // A theme change while the overview is open redraws the selected card,
    // which is a cached true render, in the new theme.
    let card = host
        .tab_overview
        .as_ref()
        .and_then(|overview| overview.selected_rect())
        .expect("the selected card was painted");
    let pixels = |frame: &[u32]| -> Vec<u32> {
        (card.y..card.y + card.h / 2)
            .flat_map(|y| frame[y * w + card.x..y * w + card.x + card.w].to_vec())
            .collect()
    };
    let before = pixels(&frame);
    let prior_theme = host.theme.clone();
    host.theme = crate::theme::builtins()
        .iter()
        .find(|theme| theme.default_bg != prior_theme.default_bg)
        .expect("a theme with another background")
        .clone();
    let mut again = vec![0u32; w * h];
    tab_overview::paint(host, &mut again, w, h);
    let after = pixels(&again);
    let target_bg = raster::pack_argb(raster::OPAQUE_ALPHA, host.theme.default_bg);
    assert_ne!(before, after, "the selected card follows the theme");
    assert!(
        after.contains(&target_bg),
        "the selected card shows the new theme's background"
    );
    host.theme = prior_theme;

    // A config reload that swaps the font file keeps the face name and the
    // metrics; the selected card is still made again from the new source.
    let renders = |host: &HostState| {
        host.tab_overview.as_ref().unwrap().status()["true_renders"]
            .as_u64()
            .unwrap()
    };
    tab_overview::paint(host, &mut again, w, h);
    let settled = renders(host);
    tab_overview::paint(host, &mut again, w, h);
    assert_eq!(
        renders(host),
        settled,
        "an unchanged repaint reuses the render"
    );
    let prior_font = host.font_path.clone();
    host.font_path = Some(std::path::PathBuf::from(
        "/nonexistent/same-family-other-file.ttf",
    ));
    tab_overview::paint(host, &mut again, w, h);
    assert_eq!(
        renders(host),
        settled + 1,
        "a new font file renders the card again"
    );
    host.font_fallback
        .push(std::path::PathBuf::from("/nonexistent/fallback.ttf"));
    tab_overview::paint(host, &mut again, w, h);
    assert_eq!(
        renders(host),
        settled + 2,
        "new fallback files render the card again"
    );
    host.font_fallback.pop();
    host.font_path = prior_font;

    // Cards are cached: a repaint with nothing new draws no minimap again.
    let live = |host: &HostState, field: &str| {
        host.tab_overview.as_ref().unwrap().status()["live"][field]
            .as_u64()
            .unwrap()
    };
    tab_overview::paint(host, &mut again, w, h);
    let minimaps = live(host, "minimap_renders");
    tab_overview::paint(host, &mut again, w, h);
    assert_eq!(
        live(host, "minimap_renders"),
        minimaps,
        "unchanged cards are reused"
    );

    // Output under the overview does not repaint the window by itself; with
    // nothing new to show, the drain's dirty flag is dropped.
    let later = Instant::now() + tab_overview::LIVE_INTERVAL * 4;
    // Settle: a first drain brings the card text up to date.
    host.dirty = true;
    tab_overview::poll(host, later, false);
    host.dirty = true;
    tab_overview::poll(host, later + tab_overview::LIVE_INTERVAL * 4, false);
    assert!(
        !host.dirty,
        "no repaint without new content under the overview"
    );
    host.dirty = true;
    tab_overview::poll(host, later + tab_overview::LIVE_INTERVAL * 8, true);
    assert!(host.dirty, "a repaint asked for before the drain stays");

    // Live: moving the selection draws at most the card that lost it as a
    // minimap. Reduced motion: every minimap is a snapshot, taken again.
    tab_overview::apply_key(host, &Key::Named(NamedKey::Home), None);
    tab_overview::paint(host, &mut again, w, h);
    let before = live(host, "minimap_renders");
    tab_overview::apply_key(host, &Key::Named(NamedKey::ArrowRight), None);
    tab_overview::paint(host, &mut again, w, h);
    assert!(
        live(host, "minimap_renders") <= before + 1,
        "live: at most the card that lost the selection is drawn again"
    );
    tab_overview::close(host);
    host.reduced_motion = true;
    assert_eq!(dispatch(host, A::TabOverview), Dispatch::Handled);
    assert_eq!(
        host.tab_overview.as_ref().unwrap().status()["live"]["reduced_motion"],
        true
    );
    tab_overview::apply_key(host, &Key::Named(NamedKey::Home), None);
    tab_overview::paint(host, &mut again, w, h);
    let before = live(host, "minimap_renders");
    tab_overview::apply_key(host, &Key::Named(NamedKey::ArrowRight), None);
    tab_overview::paint(host, &mut again, w, h);
    assert_eq!(
        live(host, "minimap_renders"),
        before + (tabs as u64 - 1),
        "reduced motion: a new selection retakes every minimap"
    );
    tab_overview::close(host);
    host.reduced_motion = false;
    assert_eq!(dispatch(host, A::TabOverview), Dispatch::Handled);

    // Card text follows the tabs while the overview is open: a tab renamed
    // under it shows its new name after the next drain, on the same clock,
    // and the selection stays on its card.
    let titles = |host: &HostState| -> Vec<String> {
        host.tab_overview.as_ref().unwrap().status()["cards"]
            .as_array()
            .unwrap()
            .iter()
            .map(|card| card["title"].as_str().unwrap().to_string())
            .collect()
    };
    let selected_title = |host: &HostState| {
        titles(host)[host.tab_overview.as_ref().unwrap().status()["selected"]
            .as_u64()
            .unwrap() as usize]
            .clone()
    };
    let before_titles = titles(host);
    let chosen = selected_title(host);
    let renamed_window = host.mux.window_ids()[0];
    host.mux
        .set_fixed_tab_name(renamed_window, Some("renamed under the overview"))
        .unwrap();
    let start = Instant::now() + tab_overview::LIVE_INTERVAL * 20;
    host.dirty = false;
    tab_overview::poll(host, start, false);
    assert_eq!(
        titles(host),
        before_titles,
        "nothing touched: the text waits"
    );
    host.dirty = true; // what the pass that saw the change leaves behind
    tab_overview::poll(host, start + tab_overview::LIVE_INTERVAL * 2, false);
    assert!(
        titles(host)
            .iter()
            .any(|title| title == "renamed under the overview"),
        "the renamed tab's card shows its new name: {:?}",
        titles(host)
    );
    assert!(host.dirty, "new card text repaints");
    if chosen != before_titles[0] {
        assert_eq!(
            selected_title(host),
            chosen,
            "the selection stays on its card"
        );
    }
    host.mux.set_fixed_tab_name(renamed_window, None).unwrap();

    let target = if front == 0 { 1 } else { 0 };
    tab_overview::apply_key(host, &Key::Named(NamedKey::Home), None);
    if target == 1 {
        tab_overview::apply_key(host, &Key::Named(NamedKey::ArrowRight), None);
    }
    tab_overview::apply_key(host, &Key::Named(NamedKey::Enter), None);
    assert!(host.tab_overview.is_none(), "Enter closes the overview");
    assert_eq!(
        host.mux.selected_tab_index(),
        target,
        "Enter opens the chosen tab"
    );

    assert_eq!(dispatch(host, A::TabOverview), Dispatch::Handled);
    tab_overview::apply_key(host, &Key::Named(NamedKey::ArrowRight), None);
    tab_overview::apply_key(host, &Key::Named(NamedKey::Escape), None);
    assert!(host.tab_overview.is_none());
    assert_eq!(
        host.mux.selected_tab_index(),
        target,
        "Escape changes nothing"
    );
    assert_eq!(dispatch(host, A::TabOverview), Dispatch::Handled);
    assert_eq!(dispatch(host, A::TabOverview), Dispatch::Handled);
    assert!(host.tab_overview.is_none(), "the action toggles it closed");
    host.space_rail.names.clear();
    host.space_rail.set_current(None);
}

fn dispatch(host: &mut HostState, action: keybind::Action) -> Dispatch {
    dispatch_action(host, action, "/bin/true", &[])
}

fn verify_dispatch(host: &mut HostState) {
    use keybind::Action as A;
    show_rail(host, space_rail::RailSide::Bottom, false);
    host.space_rail.names = vec!["alpha".into(), "beta".into()];
    host.space_rail.set_current(None);
    host.palette_recent.clear();

    let _ = host.emulator.feed(b"\x1b[?1049l");
    for _ in 0..host.emulator.screen().rows() + 4 {
        let _ = host.emulator.feed(b"history\r\n");
    }
    host.view_scroll = 0;
    assert_eq!(dispatch(host, A::ScrollLineUp), Dispatch::Handled);
    assert_eq!(host.view_scroll, 1);
    assert_eq!(host.palette_recent.first(), Some(&A::ScrollLineUp));
    assert_eq!(dispatch(host, A::ScrollLineDown), Dispatch::Handled);
    assert_eq!(host.view_scroll, 0);

    let _ = host.emulator.feed(b"hello rail\r\n");
    assert_eq!(dispatch(host, A::SelectAll), Dispatch::Handled);
    let selected = selected_clipboard_text(&host.selection, host.mux.focused().content());
    assert!(
        selected.as_deref().unwrap_or("").contains("hello rail"),
        "select all copies the viewport, got {selected:?}"
    );
    assert_eq!(dispatch(host, A::Copy), Dispatch::Handled);
    assert_eq!(dispatch(host, A::ClearScrollback), Dispatch::Handled);
    assert_eq!(host.view_scroll, 0);
    assert!(selected_clipboard_text(&host.selection, host.mux.focused().content()).is_none());

    assert_eq!(dispatch(host, A::Paste), Dispatch::Handled);

    quiet(host);
    assert_eq!(dispatch(host, A::Find), Dispatch::Handled);
    assert!(host.find.active);
    assert!(host.find.query.is_empty());

    quiet(host);
    assert_eq!(dispatch(host, A::CommandPalette), Dispatch::Handled);
    assert!(host
        .palette
        .as_ref()
        .is_some_and(|palette| palette.filter.is_none()));
    quiet(host);
    assert_eq!(dispatch(host, A::PaletteFilterNext), Dispatch::Handled);
    assert!(host
        .palette
        .as_ref()
        .is_some_and(|palette| palette.filter.is_some()));
    quiet(host);
    assert_eq!(dispatch(host, A::PaletteFilterPrev), Dispatch::Handled);
    assert!(host
        .palette
        .as_ref()
        .is_some_and(|palette| palette.filter.is_some()));

    quiet(host);
    for action in [
        A::ThemePicker,
        A::Transparency,
        A::OpenSpace,
        A::DeleteSpace,
        A::MovePaneToSpace,
    ] {
        assert_eq!(dispatch(host, action), Dispatch::Handled);
        assert!(host.theme_picker.is_none());
        assert!(host.transparency.is_none());
        assert!(host.space_picker.is_none());
    }

    host.walkthrough = None;
    assert_eq!(dispatch(host, A::Walkthrough), Dispatch::Handled);
    assert!(
        host.walkthrough.is_some(),
        "walkthrough starts when none is open"
    );
    let progress = walkthrough::progress_path();
    if let Some(dir) = progress.parent() {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(&progress, b"not-progress").unwrap();
    assert_eq!(dispatch(host, A::WalkthroughReset), Dispatch::Handled);
    assert!(host.walkthrough.is_some());
    let rewritten = std::fs::read(&progress).unwrap_or_default();
    assert_ne!(rewritten, b"not-progress");

    assert_eq!(requested_font_zoom_steps(host), 0);
    assert_eq!(dispatch(host, A::IncreaseFontSize), Dispatch::Handled);
    assert_eq!(requested_font_zoom_steps(host), 1);
    assert_eq!(dispatch(host, A::DecreaseFontSize), Dispatch::Handled);
    assert_eq!(requested_font_zoom_steps(host), 0);
    assert_eq!(dispatch(host, A::IncreaseFontSize), Dispatch::Handled);
    assert_eq!(requested_font_zoom_steps(host), 1);
    assert_eq!(dispatch(host, A::ResetFontSize), Dispatch::Handled);
    assert_eq!(requested_font_zoom_steps(host), 0);

    host.spacing.chrome_style = config::ChromeStyle::Classic;
    let classic = host.bar_color;
    assert_eq!(dispatch(host, A::BarColorNext), Dispatch::Handled);
    assert_eq!(host.bar_color, classic);
    host.spacing.chrome_style = config::ChromeStyle::Graphite;
    assert_eq!(dispatch(host, A::BarColorNext), Dispatch::Handled);
    assert_ne!(host.bar_color, classic);
    let stepped = host.bar_color;
    assert_eq!(dispatch(host, A::BarColorPrev), Dispatch::Handled);
    assert_ne!(host.bar_color, stepped);

    host.spacing.chrome_style = config::ChromeStyle::Classic;
    quiet(host);
    assert_eq!(dispatch(host, A::ChromeLayout), Dispatch::Handled);
    assert!(
        host.space_panel.is_none(),
        "classic chrome has no layout page"
    );
    host.spacing.chrome_style = config::ChromeStyle::Graphite;
    assert_eq!(dispatch(host, A::ChromeLayout), Dispatch::Handled);
    assert_eq!(panel_header(host).as_deref(), Some("LAYOUT"));

    host.spacing.layout = config::LayoutMode::Bars;
    host.spacing.sidebar_collapsed = false;
    assert_eq!(dispatch(host, A::SidebarCollapse), Dispatch::Handled);
    assert!(!host.spacing.sidebar_collapsed);
    host.spacing.layout = config::LayoutMode::Sidebar;
    host.spacing.chrome_style = config::ChromeStyle::Graphite;
    App::refit_geom(host, host.window.inner_size(), Some("sidebar collapse"));
    assert_eq!(dispatch(host, A::SidebarCollapse), Dispatch::Handled);
    assert!(host.spacing.sidebar_collapsed);

    show_rail(host, space_rail::RailSide::Off, false);
    host.space_rail.leave();
    assert_eq!(dispatch(host, A::SpaceRailFocus), Dispatch::Handled);
    assert!(!host.space_rail.is_active());
    show_rail(host, space_rail::RailSide::Bottom, true);
    host.space_rail.names = vec!["alpha".into(), "beta".into()];
    host.space_rail.set_current(Some("alpha".into()));
    assert_eq!(dispatch(host, A::SpaceRailFocus), Dispatch::Handled);
    assert!(host.space_rail.is_active());

    quiet(host);
    host.space_rail.leave();
    host.dirty = false;
    assert_eq!(dispatch(host, A::SpaceRailContextMenu), Dispatch::Handled);
    assert!(host.context_menu.is_none());
    assert!(!host.dirty);
    host.space_rail.focus = Some(0);
    assert_eq!(dispatch(host, A::SpaceRailContextMenu), Dispatch::Handled);
    assert!(matches!(
        host.context_menu_target,
        Some(ContextMenuTarget::RailSpace(0))
    ));

    quiet(host);
    assert_eq!(dispatch(host, A::SpaceSettings), Dispatch::Handled);
    assert!(
        host.settings.is_some(),
        "SpaceSettings opens Full Settings by default"
    );
    assert!(host.space_panel.is_none());

    quiet(host);
    host.settings = None;
    std::fs::write(config::config_path(), "settings_panel = false\n").unwrap();
    assert_eq!(dispatch(host, A::SpaceSettings), Dispatch::Handled);
    assert_eq!(panel_header(host).as_deref(), Some("SPACES SETTINGS"));
    assert!(host.settings.is_none());

    quiet(host);
    host.settings = None;
    assert_eq!(dispatch(host, A::FullSettings), Dispatch::Handled);
    assert!(
        host.settings.is_some(),
        "FullSettings opens Full Settings even when settings_panel is false"
    );
    let _ = std::fs::remove_file(config::config_path());
    quiet(host);
    host.settings = None;
    assert_eq!(dispatch(host, A::UpdateRestart), Dispatch::Handled);
    assert_eq!(panel_header(host).as_deref(), Some("UPDATE AND RESTART"));
    quiet(host);
    assert_eq!(dispatch(host, A::RecentMessages), Dispatch::Handled);
    assert_eq!(panel_header(host).as_deref(), Some("RECENT MESSAGES"));

    quiet(host);
    host.terminal_messages = false;
    assert_eq!(dispatch(host, A::TerminalSwitcher), Dispatch::Handled);
    assert!(!host.terminal_messages);
    assert!(host.terminal_targets.is_some());
    assert_eq!(
        host.space_picker.as_ref().map(|picker| picker.kind),
        Some(palette::SpacePickerKind::Open)
    );
    quiet(host);
    assert_eq!(dispatch(host, A::AgentMessages), Dispatch::Handled);
    assert!(host.terminal_messages);
    assert!(host.terminal_targets.is_some());

    quiet(host);
    // The action hands the Space to `pmux space monitor` in the background
    // and says so; it never opens a tab of its own.
    let tabs = host.mux.tab_count();
    assert_eq!(dispatch(host, A::ActivityMonitor), Dispatch::Handled);
    assert_eq!(host.mux.tab_count(), tabs);
    assert!(
        toast_text(host).contains("Activity Monitor"),
        "{}",
        toast_text(host)
    );
    // A second request while the first runs does not start another helper.
    assert_eq!(dispatch(host, A::ActivityMonitor), Dispatch::Handled);
    host.activity_monitor = Default::default();

    host.space_polish.undo = None;
    assert_eq!(dispatch(host, A::UndoSpaceChange), Dispatch::Handled);
    assert!(
        toast_text(host).contains("Nothing to undo"),
        "{}",
        toast_text(host)
    );

    host.space_rail.set_current(None);
    host.space_rail.leave();
    assert_eq!(dispatch(host, A::SaveSpace), Dispatch::Handled);
    assert_eq!(
        host.space_rail.edit.as_ref().map(|edit| edit.target),
        Some(None)
    );
    host.space_rail.set_current(Some("alpha".into()));
    host.space_polish.failed = false;
    assert_eq!(dispatch(host, A::SaveSpace), Dispatch::Handled);
    let saved = toast_text(host);
    assert!(
        host.space_polish.failed || saved.contains("Saved"),
        "saving the current space reports a result, got {saved}"
    );

    host.dirty = false;
    assert_eq!(dispatch(host, A::JumpNeedsYou), Dispatch::Handled);

    host.space_rail.names = vec!["alpha".into(), "beta".into()];
    host.space_rail.set_current(Some("alpha".into()));
    clear_toasts(host);
    assert_eq!(dispatch(host, A::SpaceRailNext), Dispatch::Handled);
    assert!(
        toast_text(host).contains("opening space beta"),
        "next space asks to open beta, got {}",
        toast_text(host)
    );
    host.space_rail.names.clear();
    let before = toast_text(host);
    assert_eq!(dispatch(host, A::SpaceRailPrev), Dispatch::Handled);
    assert_eq!(toast_text(host), before, "no neighbour means no new toast");

    assert!(host.palette.is_none());
    assert_eq!(dispatch(host, A::NewWindow), Dispatch::OpenWindow);
    assert_eq!(dispatch(host, A::OpenConfig), Dispatch::OpenConfig);
    assert_eq!(dispatch(host, A::Quit), Dispatch::Exit);

    host.session_prompt = None;
    let tabs = host.mux.tab_count();
    assert_eq!(dispatch(host, A::NewBlankTab), Dispatch::Handled);
    assert!(host.session_prompt.is_none());
    assert_eq!(host.mux.tab_count(), tabs + 1, "a blank tab opens a shell");
    expect_named_terminal(host, A::NewSessionTab, None);
    expect_blank_split(host, A::BlankSplitRight, prismattyc_mux::Axis::Horizontal);
    expect_blank_split(host, A::BlankSplitDown, prismattyc_mux::Axis::Vertical);
    expect_named_terminal(
        host,
        A::SessionSplitRight,
        Some(prismattyc_mux::Axis::Horizontal),
    );
    expect_named_terminal(
        host,
        A::SessionSplitDown,
        Some(prismattyc_mux::Axis::Vertical),
    );

    assert_eq!(dispatch(host, A::FocusLeft), Dispatch::Handled);
    while host.mux.tab_count() > 1 {
        let before = host.mux.tab_count();
        assert_eq!(dispatch(host, A::CloseTab), Dispatch::Handled);
        assert!(host.mux.tab_count() < before, "close tab removes one");
    }
    assert_eq!(dispatch(host, A::Detach), Dispatch::Exit);
}

fn requested_font_zoom_steps(host: &HostState) -> i8 {
    host.pending_font_load
        .as_ref()
        .map_or(host.font_zoom_steps, |pending| pending.selection.zoom_steps)
}
