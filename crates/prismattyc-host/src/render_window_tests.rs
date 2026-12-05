//! Real-window render tests. Each test process owns a private Xvfb display.

use super::*;
use std::os::unix::{fs::PermissionsExt, process::CommandExt};
use std::process::{Child, Command, Stdio};
use winit::platform::x11::EventLoopBuilderExtX11;

const CHILD_ENV: &str = "PRISMATTYC_RENDER_TEST_CHILD";
pub(super) const RESULT_ENV: &str = "PRISMATTYC_RENDER_TEST_RESULT";
const TEST_NAME: &str = "render_window_tests::real_window_paint_reaches_the_backend";

const RED_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0x0d, 0x49, 0x48, 0x44, 0x52, 0, 0, 0,
    1, 0, 0, 0, 1, 8, 2, 0, 0, 0, 0x90, 0x77, 0x53, 0xde, 0, 0, 0, 0x0c, 0x49, 0x44, 0x41, 0x54,
    0x78, 0xda, 0x63, 0xf8, 0xcf, 0xc0, 0, 0, 3, 1, 1, 0, 0xf7, 3, 0x41, 0x43, 0, 0, 0, 0, 0x49,
    0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("pt283-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Own the whole child process group and reap the direct child on panic too.
struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = prismattyc_process::status(
            Command::new("kill")
                .args(["-TERM", "--", &format!("-{}", self.0.id())])
                .stdout(Stdio::null())
                .stderr(Stdio::null()),
        );
        for _ in 0..20 {
            if self.0.try_wait().ok().flatten().is_some() {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn real_window_paint_reaches_the_backend() {
    if std::env::var_os(CHILD_ENV).is_some() {
        paint_in_real_window(false, false);
        std::fs::write(std::env::var_os(RESULT_ENV).unwrap(), b"complete").unwrap();
        return;
    }
    run_in_private_display(TEST_NAME);
}

/// The chrome damage cases repaint each change several times over, so they get
/// a window of their own and the display timeout of their own.
#[test]
fn real_window_chrome_changes_reach_the_backend() {
    if std::env::var_os(CHILD_ENV).is_some() {
        paint_in_real_window(false, true);
        std::fs::write(std::env::var_os(RESULT_ENV).unwrap(), b"complete").unwrap();
        return;
    }
    run_in_private_display("render_window_tests::real_window_chrome_changes_reach_the_backend");
}

#[test]
fn hyperlink_hover_respects_session_modal_and_view_lifetime() {
    if std::env::var_os(CHILD_ENV).is_none() {
        run_in_private_display(
            "render_window_tests::hyperlink_hover_respects_session_modal_and_view_lifetime",
        );
        return;
    }
    struct HoverProof {
        app: App,
        completed: bool,
    }
    impl ApplicationHandler<UserAction> for HoverProof {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            let id = self.app.open_window(event_loop, false).unwrap();
            let host = self.app.windows.get_mut(&id).unwrap();
            let pane = host.mux.focused_id();
            let rect = host.mux.rects().next().unwrap().1;
            let (x, y, _, _) = host.mux.geom().pane_content_px(rect);
            host.pointer_px = Some((x as f64 + 1.0, y as f64 + 1.0));
            let (cols, rows) = host.mux.geom().content_cells(rect);
            host.mux.focused_mut().emulator = Emulator::new(cols, rows, 0);
            let link = b"https://moonbase2090.com/";
            let _ = host.mux.focused_mut().emulator.feed(link);
            sync_chrome_hover(host);
            assert_eq!(
                host.hyperlink_hover.url(),
                Some("https://moonbase2090.com/")
            );

            session_prompt::retry_space(host, "hover-space".into(), "hover".into(), "".into());
            assert!(host.session_prompt.is_some());
            sync_chrome_hover(host);
            assert_eq!(host.hyperlink_hover.url(), None);
            session_prompt::finish(host, false);
            sync_chrome_hover(host);
            assert_eq!(
                host.hyperlink_hover.url(),
                Some("https://moonbase2090.com/")
            );

            host.mux
                .mark_attach_session(pane, "1".into(), "hover".into());
            assert!(session_prompt::rename(
                host,
                pane,
                keybind::Action::RenamePane
            ));
            sync_chrome_hover(host);
            assert_eq!(host.hyperlink_hover.url(), None);
            session_prompt::finish(host, false);
            sync_chrome_hover(host);
            assert_eq!(
                host.hyperlink_hover.url(),
                Some("https://moonbase2090.com/")
            );

            host.mux.retain_local_terminal(pane);
            assert!(!local_views::switch(host, Some("plain".into())).unwrap());
            assert!(host.hyperlink_hover.url().is_none());
            let plain_pane = host.mux.focused_id();
            host.mux.retain_local_terminal(plain_pane);
            host.mux.focused_mut().emulator = Emulator::new(cols, rows, 0);
            let _ = host
                .mux
                .focused_mut()
                .emulator
                .feed(&vec![b'x'; link.len()]);
            sync_chrome_hover(host);
            assert_eq!(host.hyperlink_hover.url(), None);

            for _ in 0..2 {
                assert!(local_views::switch(host, None).unwrap());
                assert!(host.hyperlink_hover.url().is_none());
                sync_chrome_hover(host);
                assert_eq!(
                    host.hyperlink_hover.url(),
                    Some("https://moonbase2090.com/")
                );
                assert!(!local_views::switch(host, None).unwrap());
                assert_eq!(
                    host.hyperlink_hover.url(),
                    Some("https://moonbase2090.com/")
                );
                assert!(local_views::switch(host, Some("plain".into())).unwrap());
                assert!(host.hyperlink_hover.url().is_none());
                sync_chrome_hover(host);
                assert_eq!(host.hyperlink_hover.url(), None);
            }
            self.completed = true;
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
        ..Default::default()
    };
    let app = App::new(cli, config, None, event_loop.create_proxy()).unwrap();
    let mut proof = HoverProof {
        app,
        completed: false,
    };
    event_loop.run_app(&mut proof).unwrap();
    assert!(proof.completed);
    std::fs::write(std::env::var_os(RESULT_ENV).unwrap(), b"complete").unwrap();
}

/// An open modal blurs pane cells. GPU capture must not punch those cells
/// out of the buffer the scrim reads.
#[cfg(feature = "gpu")]
#[test]
fn modal_scrim_blurs_gpu_pane_cells() {
    const NAME: &str = "render_window_tests::modal_scrim_blurs_gpu_pane_cells";
    if std::env::var_os(CHILD_ENV).is_none() {
        run_in_private_display(NAME);
        return;
    }
    struct Proof {
        app: App,
        completed: bool,
    }
    impl ApplicationHandler<UserAction> for Proof {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            let id = self.app.open_window(event_loop, false).unwrap();
            let host = self.app.windows.get_mut(&id).unwrap();
            host.reduced_motion = true;
            host.capture_gpu_panes = true;
            // The command palette is a fixed card almost as large as the
            // default window, so every pane cell sits under the opaque
            // panel. A content-sized prompt leaves cells for the scrim.
            host.space_rail.begin_new();
            let painted = frame(host);
            let stride = host.window.inner_size().width as usize;
            let rect = host.mux.rects().next().expect("pane").1;
            let (origin_x, origin_y, width, height) = host.mux.geom().pane_content_px(rect);
            let layout = host.palette_layout.as_ref().expect("modal card");
            let mut sample = None;
            'scan: for py in origin_y..origin_y + height {
                for px in origin_x..origin_x + width {
                    let inside = px >= layout.panel_x
                        && px < layout.panel_x + layout.panel_w
                        && py >= layout.panel_y
                        && py < layout.panel_y + layout.panel_h;
                    if !inside {
                        sample = Some(painted[py * stride + px]);
                        break 'scan;
                    }
                }
            }
            let pixel = sample.unwrap_or_else(|| {
                panic!(
                    "pane at {origin_x},{origin_y} {width}x{height} is inside the modal card at {},{} {}x{}",
                    layout.panel_x, layout.panel_y, layout.panel_w, layout.panel_h
                )
            });
            assert_eq!(
                pixel >> 24,
                0xff,
                "the scrim dims the pane cell; a GPU hole would be a translucent black layer"
            );
            self.completed = true;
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
        ..Default::default()
    };
    let app = App::new(cli, config, None, event_loop.create_proxy()).unwrap();
    let mut proof = Proof {
        app,
        completed: false,
    };
    event_loop.run_app(&mut proof).unwrap();
    assert!(proof.completed);
    std::fs::write(std::env::var_os(RESULT_ENV).unwrap(), b"complete").unwrap();
}

/// The modal scrim's backdrop revision, in its own window so its frames have
/// their own time budget.
#[test]
fn modal_backdrop_follows_what_lies_under_it() {
    const NAME: &str = "render_window_tests::modal_backdrop_follows_what_lies_under_it";
    if std::env::var_os(CHILD_ENV).is_none() {
        run_in_private_display(NAME);
        return;
    }
    struct Proof {
        app: App,
        completed: bool,
    }
    impl ApplicationHandler<UserAction> for Proof {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            let id = self.app.open_window(event_loop, false).unwrap();
            let host = self.app.windows.get_mut(&id).unwrap();
            App::paint(host).unwrap();
            verify_modal_backdrop_revision(host);
            self.completed = true;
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
        ..Default::default()
    };
    let app = App::new(cli, config, None, event_loop.create_proxy()).unwrap();
    let mut proof = Proof {
        app,
        completed: false,
    };
    event_loop.run_app(&mut proof).unwrap();
    assert!(proof.completed);
    std::fs::write(std::env::var_os(RESULT_ENV).unwrap(), b"complete").unwrap();
}

#[test]
fn sidebar_keeps_blank_terminal_in_inactive_space() {
    const NAME: &str = "render_window_tests::sidebar_keeps_blank_terminal_in_inactive_space";
    if std::env::var_os(CHILD_ENV).is_none() {
        run_in_private_display(NAME);
        return;
    }
    struct Proof {
        app: App,
        completed: bool,
    }
    impl ApplicationHandler<UserAction> for Proof {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            let id = self.app.open_window(event_loop, false).unwrap();
            let host = self.app.windows.get_mut(&id).unwrap();
            let alpha_owner = prismattyc_mux::new_space_id().unwrap();
            let beta_owner = prismattyc_mux::new_space_id().unwrap();
            for (name, owner) in [("alpha", &alpha_owner), ("beta", &beta_owner)] {
                let space = serde_json::from_value(serde_json::json!({
                    "version": 2, "saved_at_unix": 0, "sessions": [], "id": owner
                }))
                .unwrap();
                prismattyc_mux::save_space(&spaces_dir(), name, &space).unwrap();
                load_space(&spaces_dir(), name).unwrap();
            }
            host.space_rail.names = vec!["alpha".into(), "beta".into()];
            host.space_rail.set_current(Some("alpha".into()));
            host.mux.space_id = Some(alpha_owner.clone());
            let pane = host.mux.focused_id();
            host.mux.retain_local_terminal(pane);
            host.mux.set_pane_title(pane, Some("Blank keeper".into()));
            let child = host.mux.focused().child_pid().unwrap();
            let project = |host: &HostState| {
                graphite_sidebar_tree(
                    host,
                    &host.mux.tab_infos(),
                    &host.mux.tab_pane_mail(),
                    &host.mux.tab_pane_attention(),
                )
            };
            let before = project(host);
            assert_eq!(before.spaces[0].tabs[0].panes[0].title, "Blank keeper");
            assert!(!local_views::switch(host, Some(beta_owner)).unwrap());
            host.space_rail.set_current(Some("beta".into()));
            let parked = &host.local_views.parked[&Some(alpha_owner.clone())].mux;
            assert_eq!(parked.focused_id(), pane);
            assert_eq!(parked.focused().child_pid(), Some(child));
            assert!(parked.focused().child_alive);
            let away = project(host);
            assert_eq!(
                away.spaces[0].tabs.len(),
                1,
                "parked blank tab vanished from sidebar"
            );
            assert_eq!(away.spaces[0].tabs[0].panes[0].title, "Blank keeper");
            assert!(!away.spaces[0].tabs[0].selected);
            assert!(!away.spaces[0].tabs[0].panes[0].focused);
            let original = load_space(&spaces_dir(), "alpha").unwrap();
            let mut replacement = original.clone();
            replacement.id = Some(prismattyc_mux::new_space_id().unwrap());
            prismattyc_mux::save_space(&spaces_dir(), "alpha", &replacement).unwrap();
            assert!(
                project(host).spaces[0].tabs.is_empty(),
                "a replacement Space must not borrow the old owner's blank terminal"
            );
            prismattyc_mux::save_space(&spaces_dir(), "alpha", &original).unwrap();
            assert!(local_views::switch(host, Some(alpha_owner)).unwrap());
            host.space_rail.set_current(Some("alpha".into()));
            assert_eq!(host.mux.focused_id(), pane);
            assert_eq!(host.mux.focused().child_pid(), Some(child));
            assert_eq!(
                project(host).spaces[0].tabs[0].panes[0].title,
                "Blank keeper"
            );
            self.completed = true;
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
        ..Default::default()
    };
    let app = App::new(cli, config, None, event_loop.create_proxy()).unwrap();
    let mut proof = Proof {
        app,
        completed: false,
    };
    event_loop.run_app(&mut proof).unwrap();
    assert!(proof.completed);
    std::fs::write(std::env::var_os(RESULT_ENV).unwrap(), b"complete").unwrap();
}

#[test]
#[should_panic(expected = "window fixture did not complete")]
fn missing_child_test_is_rejected() {
    // Rust's test harness returns success when --exact matches no tests.
    // A completion marker must reject that success without window assertions.
    run_in_private_display("render_window_tests::nonexistent_fixture");
}

pub(super) fn run_in_private_display(test_name: &str) {
    // Prepare dependencies before the private child's display timeout starts.
    // A host-only cargo test does not build the mux package's executables.
    crate::test_support::mux_bin_dir();
    let scratch = Scratch::new();
    let started = Instant::now();
    let time_scale = std::env::var("PRISMATTYC_TEST_TIME_SCALE")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(1)
        .clamp(1, 10);
    let (_display, number) = start_private_display(&scratch, started, time_scale);
    let display_ready = started.elapsed();
    let mut command = window_child_command(&scratch, number, test_name);
    let mut child = ChildGuard(prismattyc_process::spawn(&mut command).unwrap());
    let status = loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            break status;
        }
        assert!(
            started.elapsed() < Duration::from_secs(30 * time_scale),
            "window test child timed out\n{}\n{}",
            std::fs::read_to_string(scratch.0.join("test.stdout")).unwrap_or_default(),
            std::fs::read_to_string(scratch.0.join("test.stderr")).unwrap_or_default()
        );
        thread::sleep(Duration::from_millis(10));
    };
    let stdout = std::fs::read_to_string(scratch.0.join("test.stdout")).unwrap();
    let stderr = std::fs::read_to_string(scratch.0.join("test.stderr")).unwrap();
    eprintln!(
        "PT283 display_startup={display_ready:?} total={:?}\n{stdout}\n{stderr}",
        started.elapsed()
    );
    assert!(status.success(), "real-window child failed ({status})");
    assert_eq!(
        std::fs::read(scratch.0.join("result")).ok().as_deref(),
        Some(b"complete".as_slice()),
        "window fixture did not complete; the child may have selected zero tests"
    );
}

/// Keep display allocation separate from the child test's deadline and result.
fn start_private_display(
    scratch: &Scratch,
    started: Instant,
    time_scale: u64,
) -> (ChildGuard, u32) {
    let display_file = scratch.0.join("display");
    // Xvfb allocates an unused display itself and reports only its own number
    // after initialization. Never connect to a guessed or shared :99 display.
    let mut display = ChildGuard(
        prismattyc_process::spawn(
            Command::new("Xvfb")
                .args([
                    "-displayfd",
                    "1",
                    "-screen",
                    "0",
                    "1024x768x24",
                    "-nolisten",
                    "tcp",
                ])
                .process_group(0)
                .stdout(std::fs::File::create(&display_file).unwrap())
                .stderr(std::fs::File::create(scratch.0.join("xvfb.log")).unwrap()),
        )
        .expect("real-window tests require Xvfb installed"),
    );
    let number = loop {
        if let Ok(number) = std::fs::read_to_string(&display_file)
            .unwrap()
            .trim()
            .parse::<u32>()
        {
            break number;
        }
        assert!(
            display.0.try_wait().unwrap().is_none(),
            "Xvfb exited before allocating a display: {}",
            std::fs::read_to_string(scratch.0.join("xvfb.log")).unwrap_or_default()
        );
        assert!(
            started.elapsed() < Duration::from_secs(10 * time_scale),
            "Xvfb startup timed out: {}",
            std::fs::read_to_string(scratch.0.join("xvfb.log")).unwrap_or_default()
        );
        thread::sleep(Duration::from_millis(10));
    };
    (display, number)
}

/// Give the child its own mux, configuration and display discovery paths.
fn window_child_command(scratch: &Scratch, number: u32, test_name: &str) -> Command {
    // These fixtures exercise manual restore and ID reuse after a fresh
    // daemon. Keep login recovery an explicit choice in their private config.
    let config_dir = scratch.0.join("config/prismattyc");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(config_dir.join("config.toml"), "start_at_login = false\n").unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", test_name, "--nocapture", "--test-threads=1"]);
    // Isolate host discovery and config writes from the developer's mux seat.
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if private_child_removes_env(&name) {
            command.env_remove(key);
        }
    }
    command
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("XAUTHORITY")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env("DISPLAY", format!(":{number}"))
        .env(CHILD_ENV, "1")
        .env(RESULT_ENV, scratch.0.join("result"))
        .env("XDG_CONFIG_HOME", scratch.0.join("config"))
        .env("XDG_DATA_HOME", scratch.0.join("data"))
        .env("XDG_STATE_HOME", scratch.0.join("state"))
        .env("XDG_RUNTIME_DIR", &scratch.0)
        .env("PMUX_SOCKET", scratch.0.join("pmux.sock"))
        .process_group(0)
        .stdout(std::fs::File::create(scratch.0.join("test.stdout")).unwrap())
        .stderr(std::fs::File::create(scratch.0.join("test.stderr")).unwrap());
    for name in [
        "PRISMATTYC_PROOF_SOURCE_SHA",
        "PRISMATTYC_PT68_PROOF_DIR",
        "PRISMATTYC_LAYER_DUMP",
    ] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
}

fn private_child_removes_env(name: &str) -> bool {
    name.starts_with("PMUX_")
        || (name.starts_with("PRISMATTYC_")
            && !matches!(
                name,
                "PRISMATTYC_TEST_TIME_SCALE"
                    | "PRISMATTYC_TEST_BORDER_BENCH"
                    | "PRISMATTYC_PROOF_SOURCE_SHA"
                    | "PRISMATTYC_PT68_PROOF_DIR"
            ))
}

pub(super) fn restore_in_private_window() {
    if std::env::var_os(CHILD_ENV).is_some() {
        paint_in_real_window(true, false);
        std::fs::write(std::env::var_os(RESULT_ENV).unwrap(), b"complete").unwrap();
    } else {
        run_in_private_display("restore_prompt::tests::real_window_choices");
    }
}

fn paint_in_real_window(restore_only: bool, damage_only: bool) {
    struct PaintProof {
        app: App,
        painted: bool,
        restore_only: bool,
        damage_only: bool,
    }
    impl ApplicationHandler<UserAction> for PaintProof {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            if self.restore_only {
                verify_startup_restore(&mut self.app, event_loop);
                verify_restore_keeps_float(&mut self.app, event_loop);
                self.painted = true;
                event_loop.exit();
                return;
            }
            let create_started = Instant::now();
            let id = self.app.open_window(event_loop, false).unwrap();
            let window_created = create_started.elapsed();
            let host = self.app.windows.get_mut(&id).unwrap();
            assert!(matches!(
                host.present,
                Some(PresentBackend::Softbuffer { .. })
            ));
            let backend = host.present.as_ref().unwrap();
            assert!(backend.carries_alpha(&host.window));
            let probe = PresentBackend::Probe;
            assert!(!probe.carries_alpha(&host.window));
            assert!(host.window.inner_size().width > 0);
            let _ = host.emulator.feed(b"PT-283 real window");
            assert_eq!(host.render_frame.cells_painted, 0);
            let paint_started = Instant::now();
            App::paint(host).unwrap();
            eprintln!(
                "PT283 window_create={window_created:?} paint={:?}",
                paint_started.elapsed()
            );
            assert!(host.present.is_some(), "paint must restore its backend");
            assert!(!host.dirty, "successful paint must retire dirty state");
            assert!(
                host.render_frame.cells_painted > 0,
                "the real backend must rasterize the pane, not return a no-op success"
            );
            if self.damage_only {
                chrome_damage_tests::verify(host);
                self.painted = true;
                self.app.windows.clear();
                event_loop.exit();
                return;
            }
            if std::env::var_os("PRISMATTYC_TEST_BORDER_BENCH").is_some() {
                measure_border_frame_cost(host);
                self.painted = true;
                event_loop.exit();
                return;
            }
            verify_paint_bookkeeping(host);
            verify_repaint_reasons(host);
            verify_pixels_and_overlays(host);
            verify_dir_picker_frames(host);
            verify_background(host);
            verify_alt_screen_partial_and_scrollback(host);
            verify_pane_damage_and_chrome(host);
            verify_server_protocol_cards(host);
            verify_render_guards(host);
            verify_caption_click(host);
            verify_decision_handlers(host);
            self.app.register_host_pid();
            self.app.publish_render_status();
            test_support::wait_for_render_status(&self.app);
            let snapshot =
                prismattyc_mux::host_render_status::read(&host_mux_socket().unwrap()).unwrap();
            let guards = snapshot["windows"][0]["last_raster"]["guards"]
                .as_array()
                .expect("render status guards must be an array");
            for guard in ["osd", "preedit"] {
                assert!(guards.iter().any(|value| value == guard), "missing {guard}");
            }
            assert!(!guards.iter().any(|value| value == "backend-no-partial"));
            verify_sidebar_chrome_click_with_zero_rows(self.app.windows.get_mut(&id).unwrap());
            verify_config_reload(&mut self.app, id);
            chrome_contract_tests::verify(self.app.windows.get_mut(&id).unwrap());
            self.painted = true;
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
    // Opt into alt-screen scrollback: paint_in_real_window runs the chrome
    // contract, including alt-history scroll and selection.
    let cli = Cli::parse(
        ["--no-splash", "--alt-screen-scrollback", "/bin/cat"]
            .into_iter()
            .map(String::from),
    )
    .unwrap();
    let config = config::ConfigFile {
        a11y: Some(config::A11ySection {
            os_tree: Some(false),
            announce: Some(false),
        }),
        ..config::ConfigFile::default()
    };
    let app = App::new(cli, config, None, event_loop.create_proxy()).unwrap();
    let mut proof = PaintProof {
        app,
        painted: false,
        restore_only,
        damage_only,
    };
    event_loop.run_app(&mut proof).unwrap();
    assert!(proof.painted, "the event loop must run the paint assertion");
}

/// The splash covers the restore choice. An expired countdown must not accept
/// Restore until the splash is dismissed, and dismissing it starts the wait.
fn verify_countdown_waits_for_splash(
    app: &mut App,
    event_loop: &ActiveEventLoop,
    path: &std::path::Path,
    original: &[u8],
) {
    let id = app.open_window(event_loop, false).unwrap();
    {
        let host = app.windows.get_mut(&id).unwrap();
        assert!(
            host.splash.is_some(),
            "the splash covers the restore choice"
        );
        assert!(
            host.restore_prompt.is_some(),
            "the restore choice is waiting under the splash"
        );
        restore_prompt::test_expire_countdown(host);
        restore_prompt::poll(host);
        assert!(
            host.splash.is_some() && host.restore_prompt.is_some(),
            "an expired countdown must not restore while the splash is up"
        );
        dispatch_splash_key(host, &Key::Named(NamedKey::Escape), ModifiersState::empty());
        assert!(host.splash.is_none(), "escape dismisses the splash");
        assert!(
            host.restore_prompt.is_some(),
            "dismissing the splash leaves the choice"
        );
        // The clock is the test's: the re-armed deadline is exact, and the
        // choice holds until that instant, not a moment before.
        let dismissed_at = Instant::now();
        restore_prompt::poll_at(host, dismissed_at);
        assert!(
            host.restore_prompt.is_some(),
            "dismissing the splash must not restore by itself"
        );
        let deadline = restore_prompt::test_countdown_deadline(host)
            .expect("the countdown starts when the splash is dismissed");
        assert_eq!(
            deadline,
            dismissed_at + Duration::from_secs(3),
            "the countdown re-arms for its full length from the dismissal"
        );
        restore_prompt::poll_at(host, deadline - Duration::from_millis(1));
        assert!(
            host.restore_prompt.is_some(),
            "the choice waits until the re-armed deadline"
        );
        restore_prompt::poll_at(host, deadline);
        assert!(
            host.restore_prompt.is_none(),
            "the countdown restores once the splash is gone and the deadline passes"
        );
    }
    app.windows.clear();
    std::fs::write(path, original).unwrap();
}

/// A failed server start at launch must not paint its card over the splash,
/// which owns the window's input; the card shows once the splash is gone.
fn verify_server_card_waits_for_splash(host: &mut HostState) {
    let size = host.window.inner_size();
    let mut pixels = vec![0u32; size.width as usize * size.height as usize];
    host.server = server_state::ServerState::Failed("socket directory is not writable".into());
    host.server_card_dismissed = false;
    host.server_busy = false;
    rasterize_frame(host, &mut pixels, size.width, size.height, true);
    assert!(
        !host.server_card_shown,
        "the server card must not paint above the launch splash"
    );
    dispatch_splash_key(host, &Key::Named(NamedKey::Escape), ModifiersState::empty());
    assert!(host.splash.is_none(), "escape dismisses the splash");
    rasterize_frame(host, &mut pixels, size.width, size.height, true);
    assert!(
        host.server_card_shown,
        "the failed start shows its card once the splash is dismissed"
    );
    host.server = server_state::ServerState::Running;
}

/// Wait until no open window has a layout write queued. The cache writer
/// and a test that rewrites the cache share one temp file, so an
/// overlapping write can fail the rename or replace the test's layout.
fn settle_attach_writes(app: &App) {
    for host in app.windows.values() {
        test_support::wait_for_attach_write(host);
    }
}

/// Open a cold window and accept Restore workspace with Enter.
fn restore_from_prompt(app: &mut App, event_loop: &ActiveEventLoop) -> WindowId {
    settle_attach_writes(app);
    app.windows.clear();
    let id = app.open_window(event_loop, false).unwrap();
    let host = app.windows.get_mut(&id).unwrap();
    assert!(host.restore_prompt.is_some());
    restore_prompt::dispatch_key(host, &Key::Named(NamedKey::Enter), false);
    assert!(host.restore_prompt.is_none());
    assert_eq!(host.space_rail.current.as_deref(), Some("floatspace"));
    assert_eq!(host.mux.pane_count(), 2);
    id
}

/// Restore workspace brings back a Space's floating pane, not just its tiles.
fn verify_restore_keeps_float(app: &mut App, event_loop: &ActiveEventLoop) {
    let path = attach_tabs::layout_path_from_socket(&host_mux_socket().unwrap());
    let owner = prismattyc_mux::new_space_id().unwrap();
    let session = |name: &str| {
        serde_json::json!({"name": name, "windows": [{
            "title": name, "cols": 40, "rows": 20,
            "root": {"kind": "leaf", "cwd": "/", "program": "/bin/sh"}
        }]})
    };
    let space = serde_json::from_value(serde_json::json!({
        "version": 2, "saved_at_unix": 0, "id": owner,
        "sessions": [session("float-left"), session("float-right")]
    }))
    .unwrap();
    prismattyc_mux::save_space(&spaces_dir(), "floatspace", &space).unwrap();
    let saved: attach_tabs::AttachTabsFile = serde_json::from_value(serde_json::json!({
        "tabs": [{
            "title": "pair",
            "sessions": ["float-left", "float-right"],
            "layout": {
                "kind": "split", "axis": "horizontal", "ratio": 0.5,
                "first": {"kind": "leaf", "session": "float-left"},
                "second": {"kind": "leaf", "session": "float-right"}
            }
        }],
        "focused_session": "float-right",
        "space": "floatspace",
        "space_id": owner,
        "session_names": {"float-left": "float-left", "float-right": "float-right"}
    }))
    .unwrap();
    attach_tabs::persist_if_changed(&path, &mut None, saved.clone()).unwrap();

    let id = restore_from_prompt(app, event_loop);
    let host = app.windows.get_mut(&id).unwrap();
    assert_eq!(host.mux.floated_pane(), None);
    let right = host.mux.focused_id();
    toggle_float_pane(host, right);
    assert_eq!(host.mux.floated_pane(), Some(right));
    let records = prismattyc_mux::load_floats(&spaces_dir()).unwrap();
    assert_eq!(
        records
            .floats
            .iter()
            .filter(|saved| saved.space == "floatspace")
            .count(),
        1,
        "floating the pane must save its record"
    );

    // Quit only the window, then reopen and choose Restore workspace.
    settle_attach_writes(app);
    app.windows.clear();
    attach_tabs::persist_if_changed(&path, &mut None, saved).unwrap();
    let id = restore_from_prompt(app, event_loop);
    let host = app.windows.get_mut(&id).unwrap();
    let floated = host
        .mux
        .floated_pane()
        .expect("Restore workspace dropped the floating pane");
    assert_eq!(
        host.attach_pane_sessions.get(&floated).map(String::as_str),
        Some("float-right")
    );
    app.poll_attach_tabs();
    let host = app.windows.get_mut(&id).unwrap();
    assert_eq!(
        host.mux.floated_pane(),
        Some(floated),
        "a later layout refresh must keep the restored overlay"
    );
    toggle_float_pane(host, floated);
    assert_eq!(host.mux.floated_pane(), None);
    let records = prismattyc_mux::load_floats(&spaces_dir()).unwrap();
    assert!(!records
        .floats
        .iter()
        .any(|saved| saved.space == "floatspace"));
    app.windows.clear();
}

/// The splash covers the restore card, and a click does not answer it.
fn restore_card_is_hidden_while_the_splash_is_up(host: &mut HostState) {
    host.splash.as_mut().expect("splash").animated = false;
    let covered = frame(host);
    let prompt = host.restore_prompt.take();
    let splash_only = frame(host);
    host.restore_prompt = prompt;
    assert_eq!(
        covered, splash_only,
        "the restore card must not paint over the splash"
    );
    let device_id = winit::event::DeviceId::dummy();
    host.pointer_px = Some((8.0, 8.0));
    assert!(!restore_prompt::handle_pointer(
        host,
        &WindowEvent::MouseInput {
            device_id,
            state: ElementState::Pressed,
            button: MouseButton::Left,
        }
    ));
    assert!(host.restore_prompt.is_some());
}

/// After the splash leaves, the first painted frame accepts Start fresh.
fn click_start_fresh_on_the_first_frame(
    app: &mut App,
    event_loop: &ActiveEventLoop,
    path: &std::path::Path,
    saved: &attach_tabs::AttachTabsFile,
) {
    app.windows.clear();
    let id = app.open_window(event_loop, false).unwrap();
    {
        let host = app.windows.get_mut(&id).unwrap();
        assert!(host.splash.is_some() && host.restore_prompt.is_some());
        restore_card_is_hidden_while_the_splash_is_up(host);
        restore_prompt::test_expire_countdown(host);
        host.splash = None;
        let _first = frame(host);
        let layout = host
            .palette_layout
            .clone()
            .expect("the card is on the first frame after the splash");
        assert!(
            layout.panel_h < host.font.cell_h * crate::raster::PALETTE_FIXED_HEIGHT_CELLS,
            "the prompt is {}px, the fixed card is {}px",
            layout.panel_h,
            host.font.cell_h * crate::raster::PALETTE_FIXED_HEIGHT_CELLS
        );
        let size = host.window.inner_size();
        assert!(layout.panel_x > 0 && layout.panel_y > 0);
        assert!(layout.panel_x + layout.panel_w < size.width as usize);
        assert!(layout.panel_y + layout.panel_h < size.height as usize);
        let row = layout
            .rows
            .iter()
            .find(|row| row.global == 1)
            .expect("Start fresh");
        let x = layout.panel_x + layout.panel_w / 2;
        let y = row.y + layout.geom.row_pitch_px / 2;
        assert_eq!(palette_hit(&layout, x, y), Some(1));
        host.pointer_px = Some((x as f64, y as f64));
        let device_id = winit::event::DeviceId::dummy();
        assert!(restore_prompt::handle_pointer(
            host,
            &WindowEvent::MouseInput {
                device_id,
                state: ElementState::Pressed,
                button: MouseButton::Left,
            }
        ));
        assert!(
            host.restore_prompt.is_none(),
            "Start fresh answers on the first frame"
        );
    }
    app.windows.clear();
    attach_tabs::persist_if_changed(path, &mut None, saved.clone()).unwrap();
}

/// Exercise the first-window cache boundary, not just the prompt's key map.
fn verify_startup_restore(app: &mut App, event_loop: &ActiveEventLoop) {
    app.windows.clear();
    app.cli.no_splash = false;
    app.cli.explicit_program = false;
    let fresh = app.open_window(event_loop, false).unwrap();
    assert!(
        app.windows[&fresh].splash.is_some(),
        "a fresh bare launch keeps its splash"
    );
    assert!(app.windows[&fresh].restore_prompt.is_none());
    verify_server_card_waits_for_splash(app.windows.get_mut(&fresh).unwrap());
    app.windows.clear();
    let path = attach_tabs::layout_path_from_socket(&host_mux_socket().unwrap());
    // Missing sessions fall back to a nested pmux child. The unit-test runner
    // need not have an installed pmux, so own an exited-session stand-in too.
    let bin_dir = path.parent().unwrap().join("fixture-bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let pmux = bin_dir.join(prismattyc_mux::platform::executable_name("pmux"));
    crate::test_support::write_script(&pmux, "#!/bin/sh\nexit 1\n", "700");
    std::env::set_var("PMUX", pmux);
    let saved = attach_tabs::AttachTabsFile {
        tabs: vec![
            attach_tabs::AttachTabRecord {
                title: "one".into(),
                sessions: vec!["missing-one".into()],
                layout: None,
                fixed_name: None,
            },
            attach_tabs::AttachTabRecord {
                title: "two".into(),
                sessions: vec!["missing-two".into()],
                layout: None,
                fixed_name: None,
            },
        ],
        active_tab: 1,
        focused_session: Some("missing-two".into()),
        ..Default::default()
    };
    attach_tabs::persist_if_changed(&path, &mut None, saved.clone()).unwrap();
    let original = std::fs::read(&path).unwrap();
    verify_countdown_waits_for_splash(app, event_loop, &path, &original);
    let id = app.open_window(event_loop, false).unwrap();
    app.poll_attach_tabs();
    {
        let host = app.windows.get_mut(&id).unwrap();
        assert!(host.restore_prompt.is_some());
        assert!(
            host.splash.is_some(),
            "a saved workspace still shows the splash"
        );
        restore_card_is_hidden_while_the_splash_is_up(host);
        // The choice underneath is what the rest of this fixture drives.
        host.splash = None;
        assert_eq!(host.mux.pane_count(), 1);
        assert!(host.attach_pane_sessions.is_empty());
        let pixels = frame(host);
        let size = host.window.inner_size();
        let rail = host
            .space_rail
            .layout(
                host.mux.geom(),
                size.width as usize,
                size.height as usize,
                host.spacing.space_rail_pane_names,
            )
            .unwrap();
        let (x, y, _, _) = rail
            .chip_bounds(host.space_rail.names.len(), host.space_rail.names.len())
            .unwrap();
        let rail_point = Some(((x + 1) as f64, (y + 1) as f64));
        host.pointer_px = rail_point;
        assert_eq!(
            hover_target_at_pointer(host),
            None,
            "the prompt blocks chrome hover"
        );
        assert!(host
            .render_frame
            .guards
            .contains(render_diagnostics::Guard::RestorePrompt));
        assert!(matches!(
            chrome_overlay(host),
            a11y::OverlayKind::RestorePrompt { .. }
        ));
        persist_attach_layout_from_live(host);
        assert_eq!(std::fs::read(&path).unwrap(), original);
        restore_prompt::dispatch_key(host, &Key::Named(NamedKey::Enter), true);
        assert!(host.restore_prompt.is_some(), "a held key must not answer");
        assert!(restore_prompt::handle_pointer(
            host,
            &WindowEvent::Ime(winit::event::Ime::Commit("secret".into()))
        ));
        // The prompt's buttons have frames on the rows a click selects.
        let bounds = chrome_snapshot(host, None).bounds;
        for row in 0..2 {
            let rect = bounds.overlay_rows[row].expect("restore prompt rows have frames");
            let (x, y) = (rect.x + rect.w / 2, rect.y + rect.h / 2);
            let layout = host.palette_layout.as_ref().unwrap();
            assert_eq!(palette_hit(layout, x, y), Some(row), "restore row {row}");
        }
        let device_id = winit::event::DeviceId::dummy();
        let layout = host.palette_layout.as_ref().unwrap();
        let x = (layout.panel_x + 1) as f64;
        let y = (layout.rows.iter().find(|row| row.global == 1).unwrap().y + 1) as f64;
        for position in [
            winit::dpi::PhysicalPosition::new(f64::NAN, y),
            winit::dpi::PhysicalPosition::new(-1.0, y),
            winit::dpi::PhysicalPosition::new(x, y),
        ] {
            assert!(restore_prompt::handle_pointer(
                host,
                &WindowEvent::CursorMoved {
                    device_id,
                    position
                }
            ));
        }
        assert_eq!(host.restore_prompt.as_ref().unwrap().selected, 1);
        assert!(restore_prompt::handle_pointer(
            host,
            &WindowEvent::MouseInput {
                device_id,
                state: ElementState::Pressed,
                button: MouseButton::Left,
            }
        ));
        assert!(host.restore_prompt.is_none());
        host.pointer_px = rail_point;
        assert_eq!(
            hover_target_at_pointer(host),
            Some(HoverTarget::Rail(space_rail::RailHit::Plus))
        );
        assert_ne!(frame(host), pixels, "the modal must leave the framebuffer");
    }
    app.poll_attach_tabs();
    app.poll_attach_tabs();
    let host = app.windows.get(&id).unwrap();
    assert_eq!(host.mux.pane_count(), 1);
    assert!(
        host.attach_pane_sessions.is_empty(),
        "decline must not restore husks later"
    );
    test_support::wait_for_attach_write(app.windows.get_mut(&id).unwrap());
    let declined = attach_tabs::load(&path).unwrap();
    assert!(
        declined.tabs.is_empty(),
        "Start fresh must clear the previous view"
    );
    assert_eq!(declined.space, None);
    assert_eq!(declined.space_id, None);
    assert_eq!(declined.focused_session, None);
    let later = app.open_window(event_loop, false).unwrap();
    assert!(
        app.windows[&later].restore_prompt.is_none(),
        "ask only on the first window"
    );
    assert!(app.windows[&later].cache_writer);
    assert_ne!(
        app.windows[&later].attach_layout_path.as_ref(),
        Some(&path),
        "later windows own an independent view cache"
    );
    assert!(app.windows[&later].splash.is_none());

    // A later explicit space-open cache update must still work after decline.
    let mut updated = saved.clone();
    updated.tabs[0].title = "Updated by space open".into();
    attach_tabs::persist_if_changed(&path, &mut None, updated.clone()).unwrap();
    app.poll_attach_tabs();
    let host = app.windows.get_mut(&id).unwrap();
    assert_eq!(host.mux.tab_count(), 2);
    assert_eq!(host.attach_layout.as_ref(), Some(&updated));
    assert!(host.restore_prompt.is_none());
    // Local edits must continue to persist after the startup decision.
    host.mux
        .rename_window(host.mux.active_window(), "Locally renamed")
        .unwrap();
    persist_attach_layout_from_live(host);
    test_support::wait_for_attach_write(host);
    let written = attach_tabs::load(&path).unwrap();
    assert_eq!(written.tabs[written.active_tab].title, "Locally renamed");
    assert_ne!(written, updated);
    attach_tabs::persist_if_changed(&path, &mut None, saved.clone()).unwrap();
    click_start_fresh_on_the_first_frame(app, event_loop, &path, &saved);

    // Simulate another cold launch against the same intact saved layout.
    app.windows.clear();
    let id = app.open_window(event_loop, false).unwrap();
    let host = app.windows.get_mut(&id).unwrap();
    assert!(host.restore_prompt.is_some());
    dispatch_overlay_activate(host, 0, "/bin/cat", &[]);
    assert!(host.restore_prompt.is_none());
    assert_eq!(host.mux.tab_count(), 2);
    assert_eq!(host.attach_pane_sessions.len(), 2);
    assert_eq!(host.mux.selected_tab_index(), 1);
    assert_eq!(
        host.attach_pane_sessions
            .get(&host.mux.focused_id())
            .map(String::as_str),
        Some("missing-two")
    );
    let restored = host.attach_layout.as_ref().unwrap();
    assert_eq!(restored.tabs, saved.tabs);
    assert_eq!(restored.focused_session, saved.focused_session);
    assert_eq!(
        restored
            .session_names
            .get("missing-two")
            .map(String::as_str),
        Some("missing-two")
    );
    assert!(host.mux.is_placeholder(host.mux.focused_id()));
    app.poll_attach_tabs();
    assert!(app.windows[&id].restore_prompt.is_none());
    app.windows.clear();
    // Verify the real dispatch path, in addition to the pure key map and AT.
    let id = app.open_window(event_loop, false).unwrap();
    let host = app.windows.get_mut(&id).unwrap();
    restore_prompt::dispatch_key(host, &Key::Named(NamedKey::Escape), false);
    assert!(host.restore_prompt.is_none());
    assert!(host.attach_pane_sessions.is_empty());
    test_support::wait_for_attach_write(host);
    app.windows.clear();
    let id = app.open_window(event_loop, false).unwrap();
    let host = app.windows.get(&id).unwrap();
    assert!(
        host.restore_prompt.is_none(),
        "a cold launch must keep the fresh choice"
    );
    assert!(host.attach_pane_sessions.is_empty());
    assert_eq!(host.mux.tab_count(), 1);

    // Attaching a session is not a reason to skip the splash.
    app.windows.clear();
    app.cli.attach_sessions = vec![AttachTarget {
        session: "live-one".into(),
        title: "live".into(),
    }];
    app.cli.explicit_program = false;
    app.cli.no_splash = false;
    let attached = app.open_window(event_loop, false).unwrap();
    assert!(
        app.windows[&attached].splash.is_some(),
        "a launch that attaches a session still shows the splash"
    );
    app.cli.attach_sessions.clear();
    // A queued layout write from this window shares the cache's temp file.
    settle_attach_writes(app);
    app.windows.clear();

    // An explicit later workspace update can still be restored.
    attach_tabs::persist_if_changed(&path, &mut None, saved.clone()).unwrap();
    app.windows.clear();
    let id = app.open_window(event_loop, false).unwrap();
    let host = app.windows.get_mut(&id).unwrap();
    restore_prompt::dispatch_key(host, &Key::Named(NamedKey::Enter), false);
    assert!(host.restore_prompt.is_none());
    assert_eq!(host.mux.tab_count(), 2);
    settle_attach_writes(app);
    app.windows.clear();
}

fn verify_config_reload(app: &mut App, id: WindowId) {
    let (tx, rx) = std::sync::mpsc::channel::<config::WatchDelivery>();
    app.config_rx = Some(rx);

    let mut reloaded = app.file_config.clone();
    reloaded.render_timer = Some(config::RenderTimer::Log);
    reloaded.toasts = Some(config::ToastLevel::Errors);
    {
        let host = app.windows.get_mut(&id).unwrap();
        host.render_timer = config::RenderTimer::Off;
        host.dirty = false;
        host.pending_full_repaint = None;
    }

    tx.send(Ok(reloaded.clone())).unwrap();
    app.poll_config_reload();

    assert_eq!(app.file_config, reloaded);
    let host = app.windows.get(&id).unwrap();
    assert_eq!(host.render_timer, config::RenderTimer::Log);
    assert_eq!(host.toasts, config::ToastLevel::Errors);
    assert!(host.dirty);
    assert_eq!(host.pending_full_repaint, Some(FullRepaintReason::Fallback));
}

/// Dimensioned CPU framebuffer with guards outside the renderer's slice.
/// Pixel assertions use relative frames or solid colors, not font snapshots.
fn frame(host: &mut HostState) -> Vec<u32> {
    let size = host.window.inner_size();
    let len = size.width as usize * size.height as usize;
    let mut guarded = vec![0x12345678; len + 2];
    rasterize_frame(host, &mut guarded[1..=len], size.width, size.height, false);
    assert_eq!(guarded[0], 0x12345678);
    assert_eq!(guarded[len + 1], 0x12345678);
    guarded[1..=len].to_vec()
}

fn verify_paint_bookkeeping(host: &mut HostState) {
    host.dirty = true;
    host.render_timer = config::RenderTimer::Log;
    host.render_timer_log_every_frame = false;
    host.last_render_log = None;
    host.render_window = RenderWindow {
        started_at: Some(Instant::now() - Duration::from_secs(2)),
        ..RenderWindow::default()
    };
    host.render_frame.timing.raster_us = u64::MAX;
    host.render_frame.timing.present_us = u64::MAX;
    App::paint(host).unwrap();
    assert!(host.present.is_some());
    assert!(!host.dirty);
    assert_eq!(host.render_osd.frame_count, 1);
    assert_eq!(
        host.render_osd.max_cells_painted,
        host.render_frame.cells_painted
    );
    assert_ne!(host.render_frame.timing.raster_us, u64::MAX);
    assert_ne!(host.render_frame.timing.present_us, u64::MAX);
    assert!(host.last_render_log.is_some());
    host.render_timer = config::RenderTimer::Off;

    let Some(PresentBackend::Softbuffer { fail_paint, .. }) = host.present.as_mut() else {
        panic!("fixture requires a real softbuffer backend");
    };
    *fail_paint = true;
    host.dirty = true;
    let previous_frames = host.render_window.frame_count;
    let previous_osd = host.render_osd;
    let error = App::paint(host).unwrap_err();
    assert!(error.to_string().contains("injected present failure"));
    assert_eq!(host.pending_full_repaint, Some(FullRepaintReason::Fallback));
    assert!(!host.render_frame.present_succeeded);
    assert!(
        host.dirty,
        "failed paint must leave the frame dirty for retry"
    );
    assert_eq!(host.render_window.frame_count, previous_frames);
    assert_eq!(host.render_osd, previous_osd);
    let Some(PresentBackend::Softbuffer { fail_paint, .. }) = host.present.as_mut() else {
        panic!("failed paint must restore the backend before returning its error");
    };
    *fail_paint = false;
    App::paint(host).unwrap();
    assert!(!host.dirty, "the restored real backend must paint on retry");
    assert_eq!(
        host.render_frame.full_repaint_reason,
        Some(FullRepaintReason::Fallback)
    );
    assert!(host.render_frame.present_succeeded);
    assert!(host.pending_full_repaint.is_none());
}

fn verify_repaint_reasons(host: &mut HostState) {
    host.pending_full_repaint = None;
    host.pending_full_repaint = Some(FullRepaintReason::Theme);
    frame(host);
    assert_eq!(
        host.render_frame.full_repaint_reason,
        Some(FullRepaintReason::Theme)
    );
    assert!(host.pending_full_repaint.is_none());
    let _ = host.emulator.feed(b"\x1b[?1049h");
    frame(host);
    assert_eq!(
        host.render_frame.full_repaint_reason,
        Some(FullRepaintReason::AltScreen)
    );
    let _ = host.emulator.feed(b"\x1b[?1049l");
    frame(host);
    assert_eq!(
        host.render_frame.full_repaint_reason,
        Some(FullRepaintReason::AltScreen)
    );
    host.view_scroll = 1;
    frame(host);
    assert_eq!(
        host.render_frame.full_repaint_reason,
        Some(FullRepaintReason::Scrollback)
    );
    host.view_scroll = 0;
}

/// Go to directory changes its rows, selection and query with no pane
/// damage. With partial raster, such a frame presents only damaged regions
/// (or none), so while it is open every frame must still be drawn and
/// presented whole: otherwise the picker looks frozen while it still takes
/// keys. Down goes through the window's keymap and the picker, as a key
/// press does, and the frame after it must equal a full repaint, with the
/// highlight gone from the old row and on the new one. Reduced motion keeps
/// the modal scrim still, so the two paints can be compared.
fn verify_dir_picker_frames(host: &mut HostState) {
    use winit::keyboard::{KeyCode, NamedKey, PhysicalKey};
    let size = host.window.inner_size();
    let width = size.width as usize;
    let mut pixels = vec![0; width * size.height as usize];
    let motion = host.reduced_motion;
    host.reduced_motion = true;
    paint_full(host, &mut pixels);
    paint_retained(host, &mut pixels);
    host.dir_picker = Some(dir_picker::loaded(
        "/work",
        Some("/"),
        &["app", "docs", "src"],
    ));
    let opened = paint_retained(host, &mut pixels);
    assert!(
        opened.full_repaint_reason.is_some(),
        "opening the picker must paint a full frame"
    );
    paint_retained(host, &mut pixels);
    let start = host.dir_picker.as_ref().unwrap().selected;
    for step in 1..=2 {
        let before = pixels.clone();
        dir_picker::press(
            host,
            Key::Named(NamedKey::ArrowDown),
            PhysicalKey::Code(KeyCode::ArrowDown),
        );
        let selected = host.dir_picker.as_ref().unwrap().selected;
        assert_eq!(selected, start + step, "Down moves the selection");
        let moved = rasterize_frame(host, &mut pixels, size.width, size.height, true);
        assert_eq!(
            moved,
            FrameDamage::Full,
            "a moved selection must reach the screen"
        );
        assert!(
            pixels == full_frame_oracle(host),
            "Down {step}: the retained frame must match a full repaint"
        );
        let layout = host
            .palette_layout
            .as_ref()
            .expect("the picker was laid out");
        let band = |row: usize| {
            let top = layout
                .rows
                .iter()
                .find(|laid| laid.global == row)
                .unwrap()
                .y;
            let bottom = layout
                .rows
                .iter()
                .find(|laid| laid.global == row + 1)
                .map_or(top + 1, |laid| laid.y);
            let view = layout.list_viewport;
            (top..bottom)
                .flat_map(|y| (view.x..view.x + view.width).map(move |x| y * width + x))
                .filter(|index| before[*index] != pixels[*index])
                .count()
        };
        assert!(
            band(selected - 1) > 0,
            "Down {step}: the highlight must leave row {}",
            selected - 1
        );
        assert!(
            band(selected) > 0,
            "Down {step}: the highlight must reach row {selected}"
        );
    }
    dir_picker::press(
        host,
        Key::Named(NamedKey::Escape),
        PhysicalKey::Code(KeyCode::Escape),
    );
    assert!(host.dir_picker.is_none(), "Escape closes the picker");
    let closed = paint_retained(host, &mut pixels);
    assert!(
        closed.full_repaint_reason.is_some(),
        "closing the picker must clear it"
    );
    host.reduced_motion = motion;
}

fn verify_pixels_and_overlays(host: &mut HostState) {
    // Keep the guest quiet and remove the cursor for stable frame comparisons.
    let _ = host.emulator.feed(b"\x1b[2J\x1b[H\x1b[?25l");
    let plain = frame(host);
    let _ = host.emulator.feed(b"\x1b[48;2;17;34;51m \x1b[0m");
    let colored = frame(host);
    assert_ne!(colored, plain, "SGR cell must reach the framebuffer");
    let geom = host.mux.geom();
    let (_, rect) = host.mux.rects().next().unwrap();
    let (x, y, _, _) = geom.pane_content_px(rect);
    let width = host.window.inner_size().width as usize;
    assert_eq!(
        colored[(y + host.font.cell_h / 2) * width + x + host.font.cell_w / 2] & 0xffffff,
        0x112233
    );
    let _ = host.emulator.feed(b"\x1b[2J\x1b[H");
    assert_eq!(frame(host), plain, "erasing a cell must remove its pixels");

    host.preedit = Preedit {
        text: "compose".into(),
        cursor: Some((0, 7)),
    };
    assert_ne!(
        frame(host),
        plain,
        "IME preedit must paint with the VT cursor hidden"
    );
    host.preedit = Preedit::default();
    assert_eq!(
        frame(host),
        plain,
        "clearing preedit must remove its pixels"
    );

    host.find = FindMode {
        active: true,
        query: "needle".into(),
        ..FindMode::default()
    };
    assert_ne!(frame(host), plain, "find prompt must reach the framebuffer");
    host.find = FindMode::default();
    assert_eq!(frame(host), plain);

    host.palette = Some(Palette::default());
    assert_ne!(frame(host), plain, "palette must reach the framebuffer");
    assert!(
        host.palette_layout.is_some(),
        "paint publishes the palette hit geometry"
    );
    host.palette = None;
    assert_eq!(
        frame(host),
        plain,
        "closing the palette must clear its pixels"
    );

    host.theme_picker = Some(ThemePicker {
        original: host.theme.clone(),
        selected: Some(0),
        family: None,
        scroll: 0,
        wheel_remainder_milli_px: 0,
    });
    assert_ne!(
        frame(host),
        plain,
        "theme picker must reach the framebuffer"
    );
    host.theme_picker = None;
    assert_eq!(frame(host), plain);

    host.bell_toasts.push(BellToast {
        pane: host.mux.focused_id(),
        until: Instant::now() + Duration::from_secs(10),
        label: " test bell ".into(),
        status: None,
        opens_update: false,
    });
    assert_ne!(
        frame(host),
        plain,
        "pane bell toast must reach the framebuffer"
    );
    host.bell_toasts.clear();
    assert_eq!(frame(host), plain);

    // #171: each `toasts` level gates status chips; history keeps them all.
    let recorded = host.status_history.newest_first().count();
    let hidden = host.status_history.hidden();
    host.toasts = config::ToastLevel::Off;
    rail_toast(host, " cairn: view applied ");
    rail_error_toast(host, " move failed: gone ");
    assert!(host.bell_toasts.is_empty(), "off hides every status toast");
    assert_eq!(frame(host), plain, "a hidden toast paints nothing");
    host.toasts = config::ToastLevel::Errors;
    rail_toast(host, " Saved ");
    assert!(host.bell_toasts.is_empty(), "errors hides info toasts");
    rail_error_toast(host, " Save failed ");
    assert_ne!(frame(host), plain, "errors still shows an error toast");
    host.toasts = config::ToastLevel::All;
    rail_toast(host, " opening space cairn ");
    assert_eq!(host.bell_toasts[0].label, " opening space cairn ");
    assert_eq!(
        host.status_history.newest_first().count(),
        recorded + 5,
        "every message reaches Recent messages"
    );
    assert_eq!(host.status_history.hidden(), hidden + 3);
    host.bell_toasts.clear();
    host.toasts = config::ToastLevel::default();
    assert_eq!(frame(host), plain);
}

fn verify_background(host: &mut HostState) {
    let plain = frame(host);
    set_background_png(host, Some(RED_PNG.to_vec()));
    host.background_opacity = 1.0;
    host.background_blur_px = 0;
    let image = frame(host);
    let cache = host
        .background
        .as_ref()
        .expect("PNG must build the background cache");
    assert_eq!(
        (cache.w, cache.h),
        (
            host.window.inner_size().width,
            host.window.inner_size().height
        )
    );
    // The row under the pane header: the header bar paints over the
    // background, the ground beside the panes does not.
    let ground = (host.mux.geom().top_chrome_px + host.mux.geom().pane_header_px)
        * host.window.inner_size().width as usize;
    assert_eq!(
        image[ground] & 0xffffff,
        0xff0000,
        "background image covers the outer window ground"
    );
    assert_ne!(image, plain);
    assert_eq!(
        frame(host),
        image,
        "cached background must match its first frame"
    );
    host.window_alpha = 127;
    let translucent = frame(host);
    assert_eq!(
        translucent[ground] >> 24,
        127,
        "cached background must adopt the new alpha"
    );
    host.window_alpha = OPAQUE_ALPHA;
    set_background_png(host, None);
    host.background = None;
    assert_eq!(frame(host), plain);
}

fn verify_pane_damage_and_chrome(host: &mut HostState) {
    verify_single_pane_activity_damage(host);
    let first = host.mux.focused_id();
    verify_split_panes(host, first);
    verify_steady_four_pane_partial(host);
    verify_selective_border_rings(host);
    verify_pane_local_bell(host);
    verify_cursor_only_partial_frames(host);
    verify_same_layout_tab_switch(host);
    verify_idle_pulse_damage(host);
    verify_light_cycle_settles_without_head_trails(host);
}

fn verify_pane_local_bell(host: &mut HostState) {
    let saved_enabled = host.pane_visual_bell;
    let saved_visual = host.visual_bell;
    let saved_focus = host.window_focused;
    host.pane_visual_bell = true;
    host.visual_bell = true;
    host.window_focused = false;
    let mut retained = frame(host);
    let before = retained.clone();
    let pane = host.mux.focused_id();
    let view = host.mux.focused().view_identity();
    let geom = host.mux.geom();
    let (_, _, rect) = host
        .mux
        .panes_and_rects()
        .find(|(id, _, _)| *id == pane)
        .unwrap();
    let (x, y, w, h) = geom.pane_slot_px(rect);
    let slot = PixelRect::new(x, y, w, h);
    // Keep the hold stable across the retained/full comparison on slow runners.
    let now = Instant::now() + Duration::from_secs(60);
    assert!(host
        .pane_bells
        .ring(pane.get(), view, host.mux.space_id.as_deref(), slot, now));
    let painted = paint_retained(host, &mut retained);
    assert_eq!(painted.full_repaint_reason, None);
    assert_eq!(
        painted.cells_painted, 0,
        "bell-only start must not rasterize cells"
    );
    assert_ne!(retained, before);
    let width = host.window.inner_size().width as usize;
    for (index, pixel) in retained.iter().enumerate() {
        let (px, py) = (index % width, index / width);
        if !(x..x + w).contains(&px) || !(y..y + h).contains(&py) {
            assert_eq!(
                *pixel, before[index],
                "bell altered another pane or shared chrome"
            );
        }
    }
    assert_eq!(retained, full_frame_oracle(host));
    assert!(!host
        .pane_bells
        .ring(pane.get(), view, host.mux.space_id.as_deref(), slot, now));
    host.mux
        .focused_mut()
        .emulator
        .feed(b"\x1b[999;1Hscroll during bell\r\nnext\r\n");
    paint_retained(host, &mut retained);
    assert_eq!(
        retained,
        full_frame_oracle(host),
        "scroll must not copy bell pixels"
    );
    assert!(host.pane_bells.cancel());
    let cleared = paint_retained(host, &mut retained);
    assert_eq!(cleared.full_repaint_reason, None);
    assert_eq!(
        cleared.cells_painted, 0,
        "bell-only cleanup must not rasterize cells"
    );
    assert_eq!(retained, full_frame_oracle(host));
    assert!(host.pane_bells.is_empty());
    host.pane_bells
        .ring(pane.get(), view, host.mux.space_id.as_deref(), slot, now);
    paint_retained(host, &mut retained);
    host.window_occluded = true;
    settle_pane_bells(host, Instant::now());
    assert_eq!(host.pane_bells.deadline(), None);
    host.window_occluded = false;
    paint_retained(host, &mut retained);
    assert_eq!(
        retained,
        full_frame_oracle(host),
        "occlusion cleanup must survive until paint"
    );
    host.pane_visual_bell = saved_enabled;
    host.visual_bell = saved_visual;
    host.window_focused = saved_focus;
    frame(host);
}

fn verify_single_pane_activity_damage(host: &mut HostState) {
    assert_eq!(host.mux.pane_count(), 1);
    let saved_geom = host.mux.geom();
    let saved_focused = host.window_focused;
    let saved_strip = host.tab_strip_mode;
    host.tab_strip_mode = config::TabStripMode::Multi;
    assert!(!show_tab_strip(host));
    host.mux
        .set_geom(mux::HostGeom {
            inner_pad: 1,
            pane_gap: 0,
            scrollbar_gutter_px: 0,
            ..saved_geom
        })
        .unwrap();
    let pane = host.mux.focused_mut();
    let (cols, rows) = (
        pane.emulator.screen().columns(),
        pane.emulator.screen().rows(),
    );
    pane.emulator = Emulator::new(cols, rows, 0);
    pane.mail_depth = 0;
    let _ = pane.emulator.feed(b"\x1b[Htop row\x1b[5;1H\x1b[?25l");
    for focus_loss in [true, false] {
        host.window_focused = true;
        host.mux.focused_mut().last_output_at = Some(Instant::now());
        host.mux.focused_mut().unseen_output = true;
        let mut retained = frame(host);
        let _ = host.mux.focused_mut().emulator.feed(b"\x1b[T");
        let scrolled = paint_retained(host, &mut retained);
        assert_eq!(scrolled.full_repaint_reason, None);
        assert!(scrolled.rows_scrolled_as_blit > 0);
        assert!(scrolled.cells_painted < render_cells_painted(host));
        assert_eq!(retained, full_frame_oracle(host));
        if focus_loss {
            host.window_focused = false;
        } else {
            host.mux.focused_mut().last_output_at = Some(Instant::now() - Duration::from_secs(2));
        }
        let changed = paint_retained(host, &mut retained);
        assert_eq!(changed.full_repaint_reason, None);
        assert_eq!(changed.cells_painted, 0, "focus_loss={focus_loss}");
        assert_eq!(retained, full_frame_oracle(host));
    }
    host.mux.focused_mut().unseen_output = false;
    host.mux.focused_mut().last_output_at = None;
    host.mux.set_geom(saved_geom).unwrap();
    host.tab_strip_mode = saved_strip;
    host.window_focused = saved_focused;
    frame(host);
}

fn verify_light_cycle_settles_without_head_trails(host: &mut HostState) {
    verify_activity_expiration_during_sweep(host);
    verify_mail_scroll_during_sweep(host);
    verify_light_cycle_frames(host, None);
    set_background_png(host, Some(RED_PNG.to_vec()));
    host.background_opacity = 1.0;
    host.background_blur_px = 0;
    host.window_alpha = 127;
    // Configured images force a full raster and restore the cached RGB before
    // pane alpha is applied. Check this path with a translucent surface too.
    verify_light_cycle_frames(host, Some(FullRepaintReason::Fallback));
    set_background_png(host, None);
    host.background = None;
    host.window_alpha = OPAQUE_ALPHA;
    frame(host);
}

fn verify_mail_scroll_during_sweep(host: &mut HostState) {
    let saved_geom = host.mux.geom();
    let saved_focused = host.window_focused;
    let saved_mail = host.mux.focused().mail_depth;
    host.window_focused = false;
    host.light_cycle = false;
    host.light_cycle_ms = 5_000_000;
    host.mux
        .set_geom(mux::HostGeom {
            inner_pad: 0,
            pane_gap: 0,
            scrollbar_gutter_px: 0,
            ..saved_geom
        })
        .unwrap();
    let focused = host.mux.focused_id();
    let rect = host.mux.rects().find(|(id, _)| *id == focused).unwrap().1;
    // Pad, gap, and gutter are zero, so the grid shares the slot's x and
    // width. Graphite keeps the title row above that grid and centres the
    // leftover pixels that are not a whole cell row.
    let geom = host.mux.geom();
    let (sx, sy, sw, sh) = geom.pane_slot_px(rect);
    let header = geom.chrome.pane_header();
    assert!(header > 0, "graphite pane header sits above the grid");
    let avail_h = sh.saturating_sub(header);
    let cell_h = geom.cell_h.max(1);
    let used_h = (avail_h / cell_h).saturating_mul(cell_h);
    let extra_h = avail_h.saturating_sub(used_h);
    assert_eq!(
        geom.pane_content_px(rect),
        (
            sx,
            sy.saturating_add(header).saturating_add(extra_h / 2),
            sw,
            used_h,
        )
    );
    let pane = host.mux.focused_mut();
    pane.mail_depth = 1;
    let _ = pane
        .emulator
        .feed(b"\x1b[0m\x1b[2J\x1b[Htop row\x1b[5;1H\x1b[?25l");
    host.border_anim = None;
    let mut retained = frame(host);
    host.border_anim = Some(Instant::now() - Duration::from_millis(500_000));
    host.last_cycle_step = 2;
    let unchanged = paint_retained(host, &mut retained);
    assert_eq!(unchanged.cells_painted, 0);
    assert_eq!(retained, full_frame_oracle(host));
    let _ = host.mux.focused_mut().emulator.feed(b"\x1b[T");
    let scrolled = paint_retained(host, &mut retained);
    assert_eq!(scrolled.full_repaint_reason, None);
    // Multi-pane mail is a 20px chip at the slot corner. The Graphite title
    // row is taller than that chip, so the chip sits above the grid and a
    // cell scroll may blit. A chip that still covers the grid must not.
    let (cx, cy, cw, ch) = geom.pane_content_px(rect);
    let mail = super::frame_damage::mail_chrome_box(
        super::frame_damage::PixelRect::new(sx, sy, sw, sh),
        super::frame_damage::PixelRect::new(cx, cy, cw, ch),
        host.mux.pane_count() > 1,
    );
    let mail_on_grid = mail.x < cx.saturating_add(cw)
        && cx < mail.x.saturating_add(mail.width)
        && mail.y < cy.saturating_add(ch)
        && cy < mail.y.saturating_add(mail.height);
    if mail_on_grid {
        assert_eq!(
            scrolled.rows_scrolled_as_blit, 0,
            "mail on the grid must not be copied by a scroll blit"
        );
    } else {
        assert!(
            scrolled.rows_scrolled_as_blit > 0,
            "mail above the grid leaves the cell scroll free to blit"
        );
    }
    assert!(scrolled.cells_painted > 0);
    assert!(scrolled.cells_painted < render_cells_painted(host));
    assert_eq!(
        retained,
        full_frame_oracle(host),
        "mail during downward scroll"
    );
    let unchanged = paint_retained(host, &mut retained);
    assert_eq!(unchanged.cells_painted, 0);
    assert_eq!(retained, full_frame_oracle(host));
    host.border_anim = None;
    let cleanup = paint_retained(host, &mut retained);
    assert_eq!(cleanup.cells_painted, 0);
    assert_eq!(
        retained,
        full_frame_oracle(host),
        "mail scroll after sweep cleanup"
    );
    host.mux.focused_mut().mail_depth = saved_mail;
    host.mux.set_geom(saved_geom).unwrap();
    host.window_focused = saved_focused;
    frame(host);
}

fn verify_activity_expiration_during_sweep(host: &mut HostState) {
    // Paint places the sweep head by the clock, about one pixel every few
    // seconds at this length. A slow runner could move it a pixel between a
    // retained paint and its full-repaint oracle, so a running sweep is set
    // back to the same point before each of them.
    fn pin_sweep(host: &mut HostState) {
        if host.border_anim.is_some() {
            host.border_anim = Some(sweep_started_long_ago());
        }
    }
    let paint = |host: &mut HostState, retained: &mut [u32]| {
        pin_sweep(host);
        paint_retained(host, retained)
    };
    let oracle = |host: &mut HostState| {
        pin_sweep(host);
        full_frame_oracle(host)
    };
    let saved_geom = host.mux.geom();
    let saved_focused = host.window_focused;
    host.window_focused = true;
    host.light_cycle = false;
    host.light_cycle_ms = 5_000_000;
    for padding in [0, 4, 16] {
        host.mux
            .set_geom(mux::HostGeom {
                inner_pad: padding,
                ..saved_geom
            })
            .unwrap();
        host.border_anim = None;
        host.mux.focused_mut().last_output_at = Some(Instant::now());
        host.last_pulse_step = 0;
        let mut retained = frame(host);
        host.border_anim = Some(sweep_started_long_ago());
        host.last_cycle_step = 2;
        paint(host, &mut retained);
        assert_eq!(retained, oracle(host), "active dot padding={padding}");
        for focused in [false, true, false] {
            host.mux.focused_mut().last_output_at = Some(Instant::now());
            host.window_focused = focused;
            let changed = paint(host, &mut retained);
            assert_eq!(changed.full_repaint_reason, None);
            if !focused {
                assert!(changed.cells_painted > 0);
                assert!(changed.cells_painted < render_cells_painted(host));
            }
            assert_eq!(
                retained,
                oracle(host),
                "window focused={focused} padding={padding}"
            );
            let unchanged = paint(host, &mut retained);
            assert_eq!(unchanged.cells_painted, 0);
            assert_eq!(retained, oracle(host));
        }
        host.border_anim = None;
        let unfocused_cleanup = paint(host, &mut retained);
        assert_eq!(unfocused_cleanup.cells_painted, 0);
        assert_eq!(
            retained,
            oracle(host),
            "unfocused cleanup padding={padding}"
        );
        host.window_focused = true;
        host.mux.focused_mut().last_output_at = Some(Instant::now());
        paint(host, &mut retained);
        assert_eq!(retained, oracle(host), "focus regain after cleanup");
        host.border_anim = Some(sweep_started_long_ago());
        paint(host, &mut retained);
        host.mux.focused_mut().last_output_at = Some(Instant::now() - Duration::from_secs(2));
        assert!(!host.mux.focused().is_active());
        let expired = paint(host, &mut retained);
        assert_eq!(expired.full_repaint_reason, None);
        assert!(expired.cells_painted > 0);
        assert!(expired.cells_painted < render_cells_painted(host));
        assert_eq!(retained, oracle(host), "expired dot padding={padding}");
        let next = paint(host, &mut retained);
        assert_eq!(next.cells_painted, 0);
        assert_eq!(retained, oracle(host));
        host.border_anim = None;
        let cleanup = paint(host, &mut retained);
        assert_eq!(cleanup.cells_painted, 0);
        assert_eq!(retained, oracle(host), "sweep cleanup padding={padding}");
        let idle = paint(host, &mut retained);
        assert_eq!(idle.cells_painted, 0);
        assert_eq!(retained, oracle(host));
    }
    host.mux.set_geom(saved_geom).unwrap();
    host.window_focused = saved_focused;
    frame(host);
}

/// A sweep start 500 s back: a tenth of the way through the check's
/// 5,000,000 ms sweep.
fn sweep_started_long_ago() -> Instant {
    Instant::now() - Duration::from_millis(500_000)
}

fn verify_light_cycle_frames(host: &mut HostState, expected_full: Option<FullRepaintReason>) {
    host.light_cycle = true;
    // Slow the clock so retained and full-oracle paints use the same pixel phase.
    host.light_cycle_ms = 5_000_000;
    host.light_cycle_head = true;
    let mut retained = frame(host);
    let painted_cells = if expected_full.is_some() {
        render_cells_painted(host)
    } else {
        0
    };
    for step in [2, 6, 10, 14] {
        host.border_anim = Some(Instant::now() - Duration::from_millis(step * 250_000));
        host.last_cycle_step = step as u8;
        let painted = paint_retained(host, &mut retained);
        assert_eq!(painted.full_repaint_reason, expected_full);
        assert_eq!(painted.cells_painted, painted_cells);
        assert_eq!(
            retained,
            full_frame_oracle(host),
            "mid-sweep pixels at step {step}"
        );
    }
    // New terminal content under a running head must survive later cleanup.
    let _ = host
        .mux
        .focused_mut()
        .emulator
        .feed(b"\x1b[1;1Hchanged edge\x1b[?25l");
    paint_retained(host, &mut retained);
    assert_eq!(retained, full_frame_oracle(host), "output during sweep");
    let _ = host
        .mux
        .focused_mut()
        .emulator
        .feed(b"\x1b[999;1Hscroll under border\r\n");
    paint_retained(host, &mut retained);
    assert_eq!(retained, full_frame_oracle(host), "scroll during sweep");
    // Switching panes must still restore both pane surfaces and their alphas.
    let other = host
        .mux
        .active_pane_ids()
        .into_iter()
        .find(|id| *id != host.mux.focused_id())
        .unwrap();
    assert!(host.mux.focus(other));
    paint_retained(host, &mut retained);
    assert_eq!(
        retained,
        full_frame_oracle(host),
        "focus change during sweep"
    );
    host.border_anim = None;
    let settled = paint_retained(host, &mut retained);
    assert_eq!(settled.full_repaint_reason, expected_full);
    assert_eq!(settled.cells_painted, painted_cells);
    let oracle = full_frame_oracle(host);
    let different = retained.iter().zip(&oracle).filter(|(a, b)| a != b).count();
    assert_eq!(
        different, 0,
        "settled light-cycle must clear every old head pixel"
    );
    host.light_cycle = false;
}

fn verify_cursor_only_partial_frames(host: &mut HostState) {
    let _ = host
        .mux
        .focused_mut()
        .emulator
        .feed(b"\x1b[0m\x1b[2J\x1b[H\x1b[?25htest");
    let mut retained = frame(host);
    // Readline uses BS for Left and CR for Home. Also cover relative CSI
    // motion across rows so both the old and new caret get repainted.
    for bytes in [
        b"\x08".as_slice(),
        b"\r",
        b"\x1b[C",
        b"\x1b[B",
        b"\x1b[A",
        b"\x1b[D",
    ] {
        let before = retained.clone();
        let _ = host.mux.focused_mut().emulator.feed(bytes);
        let painted = paint_retained(host, &mut retained);
        assert_eq!(painted.full_repaint_reason, None);
        assert!(
            painted.cells_painted > 0,
            "cursor-only output needs damage: {bytes:?}"
        );
        assert_ne!(retained, before, "caret must visibly move: {bytes:?}");
        assert_eq!(
            retained,
            full_frame_oracle(host),
            "old caret must clear: {bytes:?}"
        );
    }
}

fn verify_split_panes(host: &mut HostState, first: PaneId) {
    host.mux
        .split_focused("/bin/cat", &[], prismattyc_mux::Axis::Horizontal, 0.5)
        .unwrap();
    assert_eq!(host.mux.pane_count(), 2);
    for id in host.mux.active_pane_ids() {
        assert!(host.mux.focus(id));
        let pane = host.mux.focused_mut();
        let _ = pane.emulator.feed(if id == first {
            b"\x1b[2J\x1b[H\x1b[?25l\x1b[48;2;255;0;0m "
        } else {
            b"\x1b[2J\x1b[H\x1b[?25l\x1b[48;2;0;255;0m "
        });
    }
    let painted = frame(host);
    let width = host.window.inner_size().width as usize;
    let geom = host.mux.geom();
    for (id, rect) in host.mux.rects() {
        let (x, y, _, _) = geom.pane_content_px(rect);
        let pixel =
            painted[(y + host.font.cell_h / 2) * width + x + host.font.cell_w / 2] & 0xffffff;
        assert_eq!(
            pixel,
            if id == first { 0xff0000 } else { 0x00ff00 },
            "each pane must paint at its own content origin"
        );
    }
    for id in host.mux.active_pane_ids() {
        assert!(host.mux.focus(id));
        assert_eq!(
            host.mux
                .focused_mut()
                .emulator
                .take_damage()
                .dirty_cell_count(),
            0,
            "paint must drain each pane's damage"
        );
    }
    let chrome = frame(host);
    host.focus_border = (host.focus_border + 1) % 6;
    assert_ne!(
        frame(host),
        chrome,
        "split-pane focus chrome must use the chosen border color"
    );
}

fn verify_steady_four_pane_partial(host: &mut HostState) {
    // Steady means settled: park the default-on sweep so the retained
    // partial frame and the full oracle paint the same border.
    host.light_cycle = false;
    host.border_anim = None;
    while host.mux.pane_count() < 4 {
        host.mux
            .split_focused("/bin/cat", &[], prismattyc_mux::Axis::Horizontal, 0.5)
            .unwrap();
        frame(host);
    }
    let _ = host.mux.focus(host.mux.active_pane_ids()[0]);
    frame(host);
    let mut retained = full_frame_oracle(host);
    let _ = host
        .mux
        .focused_mut()
        .emulator
        .feed(b"\x1b[2;2Hfour-pane partial");
    let partial = paint_retained(host, &mut retained);
    assert_eq!(
        partial.full_repaint_reason, None,
        "steady four-pane output must use partial raster"
    );
    assert!(partial.cells_painted > 0);
    assert!(partial.cells_painted < render_cells_painted(host));
    assert_eq!(retained, full_frame_oracle(host));
}

/// Flag-on partial frames leave settled rings alone and still match a full paint.
fn verify_selective_border_rings(host: &mut HostState) {
    let saved_flag = host.selective_border_rings;
    let saved_focus = host.window_focused;
    let saved_cycle = host.light_cycle;
    let saved_pulse = host.last_pulse_step;
    let saved_output: Vec<_> = host
        .mux
        .active_pane_ids()
        .into_iter()
        .filter_map(|id| host.mux.pane(id).map(|pane| (id, pane.last_output_at)))
        .collect();
    // Activity expires after 1.5s. Restamp around each oracle so a slow
    // full paint cannot change the spaces-bar working count between the
    // retained frame and the comparison, and put the old stamps back so
    // the strip-pulse check later in this window is not racing that clock.
    let stamp_active = |host: &mut HostState| {
        let now = Instant::now();
        for id in host.mux.active_pane_ids() {
            if let Some(pane) = host.mux.pane_mut(id) {
                pane.last_output_at = Some(now);
            }
        }
    };
    host.selective_border_rings = true;
    host.window_focused = false;
    host.light_cycle = false;
    stamp_active(host);
    let mut retained = frame(host);
    let _ = host
        .mux
        .focused_mut()
        .emulator
        .feed(b"\x1b[3;2Hsteady ring");
    stamp_active(host);
    let partial = paint_retained(host, &mut retained);
    assert_eq!(
        partial.full_repaint_reason, None,
        "steady output stays partial with selective rings"
    );
    assert_eq!(
        host.border_underlay.last_restored_slots, 0,
        "a cell update must not restore settled rings"
    );
    stamp_active(host);
    assert_eq!(retained, full_frame_oracle(host));

    // A focus move rewrites unbounded chrome state and is a full frame.
    // The running-dot pulse stays partial and still crosses the top ring strip.
    host.window_focused = true;
    stamp_active(host);
    host.last_pulse_step = 0;
    let mut retained = frame(host);
    stamp_active(host);
    host.last_pulse_step = 1;
    let pulsed = paint_retained(host, &mut retained);
    assert_eq!(
        pulsed.full_repaint_reason, None,
        "a pulse step stays partial with selective rings"
    );
    assert!(
        host.border_underlay.last_restored_slots >= 1,
        "pulse damage under the ring restores that ring"
    );
    stamp_active(host);
    assert_eq!(
        retained,
        full_frame_oracle(host),
        "a restored pulse ring must match a full repaint"
    );

    host.selective_border_rings = saved_flag;
    host.window_focused = saved_focus;
    host.light_cycle = saved_cycle;
    host.last_pulse_step = saved_pulse;
    for (id, at) in saved_output {
        if let Some(pane) = host.mux.pane_mut(id) {
            pane.last_output_at = at;
        }
    }
    frame(host);
}

fn verify_same_layout_tab_switch(host: &mut HostState) {
    let original_tab = host.mux.selected_tab_index();
    let original_layout = layout_snapshot(&host.mux, host.mux.geom());
    let original_panes = original_layout.panes.len();
    host.mux.new_tab("/bin/cat", &[]).unwrap();
    while host.mux.pane_count() < original_panes {
        host.mux
            .split_focused("/bin/cat", &[], prismattyc_mux::Axis::Horizontal, 0.5)
            .unwrap();
        frame(host);
    }
    let sibling_layout = layout_snapshot(&host.mux, host.mux.geom());
    let mut original_slots: Vec<_> = original_layout.panes.iter().map(|pane| pane.slot).collect();
    let mut sibling_slots: Vec<_> = sibling_layout.panes.iter().map(|pane| pane.slot).collect();
    original_slots.sort_unstable_by_key(|slot| (slot.y, slot.x, slot.width, slot.height));
    sibling_slots.sort_unstable_by_key(|slot| (slot.y, slot.x, slot.width, slot.height));
    assert_eq!(
        original_slots, sibling_slots,
        "tab fixture must keep pane geometry"
    );

    let mut retained = frame(host);
    host.mux.select_tab(original_tab).unwrap();
    let switched = paint_retained(host, &mut retained);
    assert!(
        switched.full_repaint_reason.is_some(),
        "same-layout tab switch must repaint the full frame"
    );
    assert!(
        switched
            .guards
            .contains(render_diagnostics::Guard::LayoutTransition),
        "same-layout tab switch must record the layout-transition guard"
    );
    assert_eq!(retained, full_frame_oracle(host));
    verify_strip_pulse_damage(host);
    // Leave the pulse fixture with one tab. The pulse test below exercises
    // bounded pane-dot damage, while the strip pulse is conservatively full.
    host.mux.close_tab_at(1).unwrap();
    frame(host);
}

/// The default graphite chrome paints no pulse, so there a step checks only
/// the damage bookkeeping. Classic chrome paints it: every step must show,
/// and the retained frame must still match a full repaint.
fn verify_strip_pulse_damage(host: &mut HostState) {
    assert!(host.mux.geom().chrome.graphite);
    drive_strip_pulse(host);
    with_chrome_style(host, config::ChromeStyle::Classic, |host| {
        assert_eq!(
            drive_strip_pulse(host),
            PULSE_STEPS as usize,
            "every strip pulse step must change the classic frame"
        );
    });
}

/// Paint the strip pulse through each step. Returns how many steps changed
/// the frame.
fn drive_strip_pulse(host: &mut HostState) -> usize {
    let focused = host.mux.focused_id();
    host.mux.focus(focused);
    keep_output_active(host);
    host.last_pulse_step = 0;
    let mut retained = frame(host);
    let mut changed = 0;
    for step in 1..=PULSE_STEPS as u8 {
        host.last_pulse_step = step % PULSE_STEPS as u8;
        let before = retained.clone();
        keep_output_active(host);
        let painted = paint_retained(host, &mut retained);
        assert_eq!(painted.full_repaint_reason, None);
        keep_output_active(host);
        assert_eq!(retained, full_frame_oracle(host));
        changed += usize::from(retained != before);
    }
    changed
}

/// Mark the focused pane's output as just arrived. Each paint reads the clock
/// for the pane's activity window (`ACTIVE_WINDOW`), so the retained paint and
/// the full-frame oracle each need a fresh stamp: on a slow runner the window
/// could otherwise close between the two, and they would differ.
fn keep_output_active(host: &mut HostState) {
    host.mux.focused_mut().last_output_at = Some(Instant::now());
}

/// Run `check` with the window in another chrome style, then restore it.
fn with_chrome_style(
    host: &mut HostState,
    style: config::ChromeStyle,
    check: impl FnOnce(&mut HostState),
) {
    let prior = host.spacing.chrome_style;
    host.spacing.chrome_style = style;
    App::refit_geom(host, host.window.inner_size(), Some("pulse chrome"));
    check(host);
    host.spacing.chrome_style = prior;
    App::refit_geom(host, host.window.inner_size(), Some("pulse chrome"));
}

/// As [`verify_strip_pulse_damage`], for the pane-dot pulse of a pane whose
/// terminal is idle.
fn verify_idle_pulse_damage(host: &mut HostState) {
    assert!(host.mux.geom().chrome.graphite);
    drive_idle_pulse(host);
    with_chrome_style(host, config::ChromeStyle::Classic, |host| {
        assert_eq!(
            drive_idle_pulse(host),
            3 * PULSE_STEPS as usize,
            "every pane-dot pulse step must change the classic frame"
        );
    });
}

/// Paint the pane-dot pulse through every step three times. Returns how many
/// steps changed the frame.
fn drive_idle_pulse(host: &mut HostState) -> usize {
    let prior_tab_strip_mode = host.tab_strip_mode;
    host.tab_strip_mode = config::TabStripMode::Multi;
    assert!(!show_tab_strip(host));
    let focused = host.mux.focused_id();
    let now = Instant::now();
    host.mux.focused_mut().last_output_at = Some(now);
    host.last_pulse_step = 0;
    frame(host);
    let mut retained = full_frame_oracle(host);
    let mut changed = 0;
    // Paint takes the step from `last_pulse_step`, not the clock, so the
    // steps are driven directly: every step three times over, each wrap from
    // the last step back to the first included. Waiting on the clock between
    // frames would add nothing but time to the window child's deadline.
    for step in (1..=3 * PULSE_STEPS as usize).map(|n| (n % PULSE_STEPS as usize) as u8) {
        // Keep the pane in the active dot window while the terminal itself
        // is idle.
        host.mux.focus(focused);
        keep_output_active(host);
        host.last_pulse_step = step;
        let before = retained.clone();
        let painted = paint_retained(host, &mut retained);
        assert_eq!(painted.full_repaint_reason, None);
        keep_output_active(host);
        assert_eq!(retained, full_frame_oracle(host));
        changed += usize::from(retained != before);
    }
    host.tab_strip_mode = prior_tab_strip_mode;
    changed
}

/// A server of another generation shows the server card naming the side to
/// update, and an older server of this generation shows one notice. With
/// `OVERLAY_FIT_SHOTS` set, each frame is also written as a PNG.
fn verify_server_protocol_cards(host: &mut HostState) {
    use crate::server_state::ServerState;
    let size = host.window.inner_size();
    let (width, height) = (size.width as usize, size.height as usize);
    let shot = |host: &mut HostState, name: &str| {
        let pixels = frame(host);
        crate::overlay_fit_tests::write_png(name, &pixels, width, height);
        pixels
    };
    let saved = host.server.clone();
    host.server_card_dismissed = false;
    host.server = ServerState::Failed("pmuxd startup failed: bind: address in use".into());
    let failed = shot(host, "server-card-failed-today");
    assert!(host.server_card_shown, "today's card");
    host.server = ServerState::Incompatible {
        server_generation: prismattyc_mux::PROTOCOL_VERSION - 1,
        update_server: true,
    };
    let older = shot(host, "server-card-server-needs-update");
    assert!(
        host.server_card_shown,
        "an older server's generation shows the card"
    );
    // The live update is offered only for the generation just before this
    // build's, whose update requests the app still speaks.
    let offered = crate::server_state::live_update_offered(prismattyc_mux::PROTOCOL_VERSION - 1);
    assert_eq!(
        crate::server_state::rows(&host.server).1,
        if offered {
            vec!["Update the pmux server now", "Open a local shell"]
        } else {
            vec!["Open a local shell"]
        },
        "the older generation's card"
    );
    host.server = ServerState::Incompatible {
        server_generation: prismattyc_mux::PROTOCOL_VERSION + 1,
        update_server: false,
    };
    let newer = shot(host, "server-card-app-needs-update");
    assert!(
        host.server_card_shown,
        "a newer server's generation shows the card"
    );
    assert_ne!(older, failed, "the card says why");
    assert_ne!(newer, older, "each side reads differently");
    host.server = ServerState::Running;
    let notice = crate::server_state::missing_notice(
        None,
        &prismattyc_mux::compat::ServerCompat::Compatible {
            package_version: Some("0.3.83".into()),
            features: Default::default(),
        },
    )
    .expect("an older server's notice");
    rail_toast(host, &notice);
    let _ = shot(host, "server-older-feature-notice");
    assert!(
        !host.server_card_shown,
        "an older server of this generation stays in use"
    );
    host.bell_toasts.clear();
    host.server = saved;
    let _ = frame(host);
}

/// The modal scrim learns of a change under it from the frame's damage, not
/// by reading pixels: an unchanged frame keeps the backdrop revision, and pane
/// output under an open modal moves it, so the blur is built again.
fn verify_modal_backdrop_revision(host: &mut HostState) {
    host.palette = Some(Palette::default());
    host.reduced_motion = true;
    let _ = frame(host);
    let _ = frame(host);
    let settled = host.backdrop_revision;
    let _ = frame(host);
    assert_eq!(
        host.backdrop_revision, settled,
        "a frame with nothing new under the palette keeps the revision"
    );
    let _ = host
        .emulator
        .feed(b"\x1b[2;1Hpane output under the palette");
    let _ = frame(host);
    assert_ne!(
        host.backdrop_revision, settled,
        "pane output under the palette changes the revision"
    );
    let changed = host.backdrop_revision;
    let _ = frame(host);
    assert_eq!(host.backdrop_revision, changed, "and settles again");

    // A still server card under the palette is not a change: frame after
    // frame keeps the revision and builds no new blur.
    let saved = host.server.clone();
    host.server_card_dismissed = false;
    host.server = crate::server_state::ServerState::Failed("first reason".into());
    let _ = frame(host);
    let _ = frame(host);
    assert!(host.server_card_shown, "the card sits under the palette");
    let still = host.backdrop_revision;
    let builds = host.modal_scrim.blur_builds();
    for _ in 0..10 {
        let _ = frame(host);
    }
    assert_eq!(
        host.backdrop_revision, still,
        "a still card keeps the revision"
    );
    assert_eq!(
        host.modal_scrim.blur_builds(),
        builds,
        "and builds no new blur"
    );
    // What it shows changing is a change.
    host.server = crate::server_state::ServerState::Failed("second reason".into());
    let _ = frame(host);
    assert_ne!(
        host.backdrop_revision, still,
        "the card's new text changes it"
    );
    // So is one extra giving way to another in the same frame.
    let card = host.backdrop_revision;
    host.server = saved;
    host.footer_until = Some(Instant::now() + Duration::from_secs(30));
    let _ = frame(host);
    assert!(!host.server_card_shown);
    assert_ne!(
        host.backdrop_revision, card,
        "the card giving way to the footer changes it"
    );
    host.footer_until = None;
    host.palette = None;
    host.reduced_motion = false;
    let _ = frame(host);
}

fn verify_render_guards(host: &mut HostState) {
    use render_diagnostics::Guard;
    host.pending_full_repaint = None;
    host.view_scroll = 0;
    host.preedit.text = "composition".to_owned();
    let _ = host.emulator.feed(b"\x1b[?1049h");
    frame(host);
    assert_eq!(
        host.render_frame.full_repaint_reason,
        Some(FullRepaintReason::AltScreen)
    );
    for guard in [Guard::AltScreen, Guard::Backend, Guard::Preedit] {
        assert!(
            host.render_frame.guards.contains(guard),
            "missing simultaneous guard: {guard:?}"
        );
    }
    host.bell_flash = Some(Instant::now());
    frame(host);
    assert!(host.render_frame.guards.contains(Guard::BellFlash));
    host.bell_flash = None;
    host.render_timer = config::RenderTimer::Osd;
    frame(host);
    assert!(host.render_frame.guards.contains(Guard::Osd));
    assert!(!host.render_frame.guards.contains(Guard::Backend));
}

/// Sidebar chrome stays clickable with zero Spaces: a real left press on the
/// new-Space action resolves through the stored paint and opens the new-space
/// editor instead of falling through to the panes.
fn verify_sidebar_chrome_click_with_zero_rows(host: &mut HostState) {
    let layout = host.spacing.layout;
    let collapsed = host.spacing.sidebar_collapsed;
    let pointer = host.pointer_px;
    host.spacing.layout = config::LayoutMode::Sidebar;
    host.spacing.sidebar_collapsed = false;
    frame(host);
    // A zero-Spaces paint stores no rows but keeps the chrome targets.
    host.sidebar_rows.clear();
    host.sidebar_needs_you_hits.clear();
    host.sidebar_row_count = 0;
    let action = host.sidebar_actions[1];
    assert!(
        action.w > 0 && action.h > 0,
        "the sidebar paint must record the footer actions"
    );
    let px = action.x + action.w / 2;
    let py = action.y + action.h / 2;
    assert_eq!(
        sidebar_hit_at(host, px, py),
        Some(graphite::SidebarHit::Action(1)),
        "the new-Space action still hits with zero rows"
    );
    host.pointer_px = Some((px as f64 + 0.5, py as f64 + 0.5));
    assert!(
        matches!(
            handle_sidebar_click(host, winit::event::MouseButton::Left),
            StripClickResult::Handled
        ),
        "the new-Space click must not fall through to the panes"
    );
    assert!(
        host.space_rail
            .edit
            .as_ref()
            .is_some_and(|edit| edit.target.is_none()),
        "the click must open the new-space editor"
    );
    host.space_rail.edit = None;
    host.spacing.layout = layout;
    host.spacing.sidebar_collapsed = collapsed;
    host.pointer_px = pointer;
}

fn verify_caption_click(host: &mut HostState) {
    start_walkthrough(host);
    frame(host);
    let band = walkthrough_band(host).expect("caption band");
    let show = band.show_me.expect("show me");
    host.pointer_px = Some((show.x as f64 + 1.0, show.y as f64 + 1.0));
    assert!(handle_caption_click(
        host,
        winit::event::MouseButton::Left,
        "/bin/cat",
        &[]
    ));
    let band = walkthrough_band(host).expect("band after show me");
    let skip = band.skip.expect("skip");
    host.pointer_px = Some((skip.x as f64 + 1.0, skip.y as f64 + 1.0));
    assert!(handle_caption_click(
        host,
        winit::event::MouseButton::Left,
        "/bin/cat",
        &[]
    ));
    host.pointer_px = Some((0.0, 0.0));
    assert!(!handle_caption_click(
        host,
        winit::event::MouseButton::Left,
        "/bin/cat",
        &[]
    ));
    host.pointer_px = Some((f64::NAN, 1.0));
    assert!(!handle_caption_click(
        host,
        winit::event::MouseButton::Left,
        "/bin/cat",
        &[]
    ));
}

/// Keep the framebuffer between frames, as the real softbuffer path does.
fn paint_retained(host: &mut HostState, pixels: &mut [u32]) -> RenderFrame {
    let size = host.window.inner_size();
    rasterize_frame(host, pixels, size.width, size.height, true);
    host.render_frame
}

fn paint_full(host: &mut HostState, pixels: &mut [u32]) -> RenderFrame {
    let size = host.window.inner_size();
    rasterize_frame(host, pixels, size.width, size.height, false);
    host.render_frame
}

/// Render a full-frame oracle without changing the host state used by the test.
pub(super) fn full_frame_oracle(host: &mut HostState) -> Vec<u32> {
    let size = host.window.inner_size();
    let mut pixels = vec![0x12345678; size.width as usize * size.height as usize];
    let saved_frame = host.render_frame;
    let saved_pending = host.pending_full_repaint;
    let saved_pane_damage = std::mem::take(&mut host.pane_damage);
    let saved_last_pane_views = host.last_pane_views.clone();
    let saved_last_painted_cursor_rows = host.last_painted_cursor_rows.clone();
    let saved_last_layout_snapshot = host.last_layout_snapshot.clone();
    let saved_last_chrome_snapshot = host.last_chrome_snapshot.clone();
    let saved_last_overlay_bits = host.last_overlay_bits;
    let saved_last_frame_size = host.last_frame_size;
    let saved_background = host.background.take();
    let saved_palette_layout = host.palette_layout.take();
    let saved_border_underlay = std::mem::take(&mut host.border_underlay);
    rasterize_frame(host, &mut pixels, size.width, size.height, false);
    host.render_frame = saved_frame;
    host.pending_full_repaint = saved_pending;
    host.pane_damage = saved_pane_damage;
    host.last_pane_views = saved_last_pane_views;
    host.last_painted_cursor_rows = saved_last_painted_cursor_rows;
    host.last_layout_snapshot = saved_last_layout_snapshot;
    host.last_chrome_snapshot = saved_last_chrome_snapshot;
    host.last_overlay_bits = saved_last_overlay_bits;
    host.last_frame_size = saved_last_frame_size;
    host.background = saved_background;
    host.palette_layout = saved_palette_layout;
    host.border_underlay = saved_border_underlay;
    pixels
}

fn assert_partial_matches_full(host: &mut HostState, pixels: &mut [u32]) {
    let painted = paint_retained(host, pixels);
    assert_eq!(
        painted.full_repaint_reason, None,
        "a steady TUI row update must use partial raster"
    );
    assert!(painted.cells_painted > 0);
    assert!(painted.cells_painted < render_cells_painted(host));
    assert_eq!(
        pixels,
        full_frame_oracle(host),
        "partial pixels must equal a full repaint"
    );
}

fn verify_alt_screen_partial_and_scrollback(host: &mut HostState) {
    let size = host.window.inner_size();
    let mut pixels = vec![0x12345678; size.width as usize * size.height as usize];
    let _ = host.emulator.feed(b"\x1b[2J\x1b[H\x1b[?25lprimary");
    let initial = paint_full(host, &mut pixels);
    assert!(initial.cells_painted > 0);
    let primary = pixels.clone();

    let _ = host.emulator.feed(b"\x1b[?1049h\x1b[2J\x1b[H\x1b[?25lTUI");
    assert_eq!(
        paint_retained(host, &mut pixels).full_repaint_reason,
        Some(FullRepaintReason::AltScreen)
    );
    assert_eq!(pixels, full_frame_oracle(host));
    let _ = host.emulator.feed(b"\x1b[4;1Hstatus: running");
    assert_partial_matches_full(host, &mut pixels);
    let _ = host.emulator.feed(b"\x1b[4;1H\x1b[2Kdone");
    assert_partial_matches_full(host, &mut pixels);
    let idle = pixels.clone();
    assert_eq!(paint_retained(host, &mut pixels).cells_painted, 0);
    assert_eq!(pixels, idle);

    let _ = host.emulator.feed(b"\x1b[?1049l");
    assert_eq!(
        paint_retained(host, &mut pixels).full_repaint_reason,
        Some(FullRepaintReason::AltScreen)
    );
    assert_eq!(
        pixels, primary,
        "leaving a TUI must restore the primary grid"
    );
    let _ = host.emulator.feed(b"\x1b[5;1Hprimary update");
    assert_partial_matches_full(host, &mut pixels);

    let rows = host.emulator.screen().rows();
    for row in 0..rows + 10 {
        let _ = host.emulator.feed(format!("\r\nline {row:03}").as_bytes());
    }
    let settled = paint_retained(host, &mut pixels);
    assert!(
        settled.full_repaint_reason.is_none()
            || settled.full_repaint_reason == Some(FullRepaintReason::Fallback),
        "a newly visible scrollbar stays partial unless the new lines exceed the damage threshold: {:?}",
        settled.full_repaint_reason
    );
    assert_eq!(pixels, full_frame_oracle(host));
    assert!(settled.cells_painted > 0);
    assert!(host.emulator.screen().max_view_scroll() >= 5);
    host.view_scroll = 3;
    assert_eq!(
        paint_retained(host, &mut pixels).full_repaint_reason,
        Some(FullRepaintReason::Scrollback)
    );
    assert_eq!(pixels, full_frame_oracle(host));
    let idle = pixels.clone();
    let painted = paint_retained(host, &mut pixels);
    assert_eq!(
        painted.full_repaint_reason, None,
        "an idle unchanged scrollback view needs no full repaint"
    );
    assert_eq!(painted.cells_painted, 0);
    assert_eq!(pixels, idle);
    host.view_scroll = 5;
    assert_eq!(
        paint_retained(host, &mut pixels).full_repaint_reason,
        Some(FullRepaintReason::Scrollback)
    );
    assert_eq!(pixels, full_frame_oracle(host));
    let _ = host.emulator.feed(b"\r\noutput while scrolled back");
    assert_eq!(
        paint_retained(host, &mut pixels).full_repaint_reason,
        Some(FullRepaintReason::Scrollback)
    );
    assert_eq!(
        pixels,
        full_frame_oracle(host),
        "live damage must not use live row indices in scrollback"
    );
    host.view_scroll = 0;
    assert_eq!(
        paint_retained(host, &mut pixels).full_repaint_reason,
        Some(FullRepaintReason::Scrollback)
    );
    assert_eq!(pixels, full_frame_oracle(host));
}

#[test]
fn pane_view_events_cover_both_screen_transitions_and_scrollback_output() {
    for (previous, current, damaged, expected) in [
        (None, (false, 0), false, (false, false)),
        (None, (false, 3), false, (false, true)),
        (None, (true, 0), false, (true, false)),
        (Some((false, 0)), (true, 0), true, (true, false)),
        (Some((true, 0)), (true, 0), true, (false, false)),
        (Some((true, 0)), (false, 0), false, (true, false)),
        (Some((false, 0)), (false, 3), false, (false, true)),
        (Some((false, 3)), (false, 3), false, (false, false)),
        (Some((false, 3)), (false, 3), true, (false, true)),
        (Some((false, 3)), (false, 4), false, (false, true)),
        (Some((false, 3)), (false, 0), false, (false, true)),
        (Some((false, 3)), (true, 0), true, (true, true)),
    ] {
        assert_eq!(pane_view_repaint(previous, current, damaged), expected);
    }
}

fn verify_decision_handlers(host: &mut HostState) {
    let args: Vec<String> = Vec::new();
    host.space_rail.names = vec!["pt308-test".to_string()];
    host.space_rail.leave();
    apply_space_rail_focus_action(host);
    assert!(
        host.space_rail.focus.is_some(),
        "space rail focus action must focus the current chip"
    );
    host.space_rail.leave();
    apply_save_space_action(host);
    assert!(
        host.space_rail
            .edit
            .as_ref()
            .is_some_and(|edit| edit.target.is_none()),
        "save-space action must open the new-space editor"
    );
    host.space_rail.edit = None;

    host.context_menu_target = Some(ContextMenuTarget::SpaceChip(0));
    host.context_menu = Some(ContextMenu::new(ContextMenuKind::SpaceChip));
    // Row 5 is Rename; Attach running session… is row 2.
    activate_context_menu(host, 5, "/bin/sh", &args);
    assert_eq!(
        host.space_rail.edit.as_ref().and_then(|edit| edit.target),
        Some(0),
        "space rename action must reach the rail"
    );
    host.space_rail.edit = None;
    close_context_menu(host);

    host.context_menu_target = Some(ContextMenuTarget::SpaceChip(99));
    host.context_menu = Some(ContextMenu::new(ContextMenuKind::SpaceChip));
    // Row 4 is Save current space.
    activate_context_menu(host, 4, "/bin/sh", &args);
    assert_eq!(
        host.context_menu.as_ref().and_then(|menu| menu.confirm),
        Some(4),
        "the first save activation must arm confirmation"
    );
    close_context_menu(host);

    // Clear tab name from the tab-row menu: the fixed name must go, the layout
    // must be marked for save, and the record written from live state must not
    // carry the old name back.
    let rail_window = host.mux.active_window();
    host.mux
        .set_fixed_tab_name(rail_window, Some("Graphite-Main"))
        .unwrap();
    host.layout_dirty = false;
    host.context_menu_target = Some(ContextMenuTarget::RailTab(rail_window));
    host.context_menu = Some(ContextMenu::new(ContextMenuKind::RailTab));
    activate_context_menu(host, 1, "/bin/sh", &args);
    assert!(
        host.layout_dirty,
        "clearing a tab name must mark the layout for save"
    );
    assert!(
        host.mux
            .tab_infos()
            .iter()
            .filter(|tab| tab.window == Some(rail_window))
            .all(|tab| tab.fixed_name.is_none()),
        "clearing a tab name must remove the live fixed name"
    );
    // Read back the live attach record for this window's tab. The projection
    // is the one a save would write; disk I/O is not exercised here. The
    // harness host has no attached session, so seed the focused pane first.
    host.mux.mark_attach_session(
        host.mux.focused_id(),
        "proof-session".to_string(),
        "Proof".to_string(),
    );
    let tab_index = host
        .mux
        .tab_infos()
        .iter()
        .position(|tab| tab.window == Some(rail_window))
        .expect("the rail window has a tab");
    let record = crate::local_views::records(host)
        .tabs
        .get(tab_index)
        .cloned()
        .expect("the attach record has an entry for the rail window's tab");
    assert_eq!(
        record.fixed_name, None,
        "the attach record must not carry the cleared name back"
    );
    close_context_menu(host);

    host.tab_strip_mode = config::TabStripMode::Always;
    App::refit_geom(host, host.window.inner_size(), Some("decision test"));
    // Graphite hit-testing uses the bar stored by the last paint. Classic
    // derives the close from the cell grid and does not need that cache.
    // The paint must not replace the raster the status snapshot publishes:
    // that raster still carries the preedit and OSD guards.
    let saved_frame = host.render_frame;
    frame(host);
    host.render_frame = saved_frame;
    let stride = host.window.inner_size().width as usize;
    let geom = host.mux.geom();
    let strip_top = geom.tab_strip_y();
    let strip_h = geom.top_chrome_px;
    let close = (strip_top..strip_top.saturating_add(strip_h)).find_map(|y| {
        (0..stride).find_map(|x| {
            matches!(
                host.mux.tab_strip_hit(x, y, stride, false),
                Some(mux::StripHit::Tab { close: true, .. })
            )
            .then_some((x, y))
        })
    });
    let Some((close_x, close_y)) = close else {
        panic!("real tab strip must expose a close hit (y={strip_top} h={strip_h})");
    };

    host.tab_rename = None;
    host.pointer_px = Some((close_x as f64, close_y as f64));
    assert_eq!(
        handle_strip_click(host, MouseButton::Right),
        StripClickResult::Handled
    );
    assert!(
        host.tab_rename.is_some(),
        "title-row click must rename the tab"
    );
    cancel_tab_rename(host);

    // Classic keeps a handle row under the title. Graphite's whole bar is
    // the title row, so the first pixel under the bar is outside the strip.
    let below_y = if geom.chrome.graphite {
        strip_top.saturating_add(strip_h)
    } else {
        host.font.cell_h
    };
    host.pointer_px = Some((close_x as f64, below_y as f64));
    let below = handle_strip_click(host, MouseButton::Right);
    if geom.chrome.graphite {
        assert_eq!(below, StripClickResult::NotHandled);
    } else {
        assert_eq!(below, StripClickResult::Handled);
    }
    assert!(
        host.tab_rename.is_none(),
        "a click off the title row must not rename the tab"
    );

    verify_mux_apply_wrappers(host, &args);
    verify_pane_context_apply_wrapper(host, &args);
}

fn verify_mux_apply_wrappers(host: &mut HostState, args: &[String]) {
    let _ =
        apply_mux_navigation_command(host, MuxNavigationCommand::Focus(mux::FocusDirection::Left));
    let _ = apply_mux_navigation_command(host, MuxNavigationCommand::SwapPane(1));
    let _ = apply_mux_navigation_command(host, MuxNavigationCommand::RotatePanes(1));
    let _ = apply_mux_navigation_command(host, MuxNavigationCommand::FocusLastPane);
    let _ = apply_mux_navigation_command(host, MuxNavigationCommand::LastTab);

    let _ = apply_mux_tab_command(host, MuxTabCommand::NewTab, "/bin/sh", args);
    let _ = apply_mux_tab_command(host, MuxTabCommand::CloseTab, "/bin/sh", args);
    let _ = apply_mux_tab_command(host, MuxTabCommand::NextTab, "/bin/sh", args);
    let _ = apply_mux_tab_command(host, MuxTabCommand::PrevTab, "/bin/sh", args);
    let _ = apply_mux_tab_command(host, MuxTabCommand::SelectTab(0), "/bin/sh", args);
    let _ = apply_mux_tab_command(host, MuxTabCommand::MovePaneToTab(1), "/bin/sh", args);
    let _ = apply_mux_tab_command(host, MuxTabCommand::BreakPane, "/bin/sh", args);
    let _ = apply_mux_tab_command(host, MuxTabCommand::JoinPane, "/bin/sh", args);
    let _ = apply_mux_tab_command(host, MuxTabCommand::MoveTab(1), "/bin/sh", args);
}

fn verify_pane_context_apply_wrapper(host: &mut HostState, args: &[String]) {
    let pane = host.mux.focused_id();
    for action in [
        PaneContextAction::SplitRight,
        PaneContextAction::SplitDown,
        PaneContextAction::Zoom,
        PaneContextAction::Rename,
        PaneContextAction::MovePaneNextTab,
        PaneContextAction::MoveToSpace,
        PaneContextAction::Detach,
        PaneContextAction::Close,
        PaneContextAction::SaveSpace,
    ] {
        let _ = apply_pane_context_action(host, pane, action, "/bin/sh", args);
        if matches!(action, PaneContextAction::MoveToSpace) {
            host.space_picker = None;
        }
        if matches!(action, PaneContextAction::SaveSpace) {
            host.space_rail.edit = None;
        }
    }
}

pub(super) fn session_naming_in_private_window() {
    if std::env::var_os(CHILD_ENV).is_none() {
        run_in_private_display("session_prompt::tests::real_window_session_naming");
        return;
    }
    let bin = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    std::env::set_var("PMUX", bin.join("pmux"));
    let socket = host_mux_socket().unwrap();
    std::env::set_var("PMUX_SESSION_AGENTS", socket.with_extension("agents.json"));
    let mut mux = toml_edit::Table::new();
    mux.insert("allow_mixed_case_session_names", toml_edit::value(true));
    config::save_preference(&config::config_path(), "mux", toml_edit::Item::Table(mux)).unwrap();
    let _daemon = ChildGuard(
        prismattyc_process::spawn(
            Command::new(bin.join("pmuxd"))
                .arg("--socket")
                .arg(&socket)
                .args(["--", "/bin/sh"])
                .process_group(0)
                .stdout(Stdio::null())
                .stderr(Stdio::inherit()),
        )
        .expect("build pmuxd before the session naming fixture"),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while attach_log::live_snapshot().is_none() {
        assert!(Instant::now() < deadline, "private mux did not start");
        std::thread::sleep(Duration::from_millis(10));
    }
    struct NamingProof {
        app: App,
        completed: bool,
    }
    impl ApplicationHandler<UserAction> for NamingProof {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            let id = self.app.open_window(event_loop, false).unwrap();
            let host = self.app.windows.get_mut(&id).unwrap();
            assert_eq!(host.mux.pane_count(), 1);
            assert!(show_tab_strip(host), "single-pane launch must show the tab");
            assert!(host.mux.geom().top_chrome_px > 0);
            let before = attach_log::live_snapshot().unwrap().sessions.len();
            // The window opens with the restore prompt, a modal, so its
            // scrim fades in. Settle it at once so frames compare by content.
            host.reduced_motion = true;
            let plain = frame(host);
            assert!(
                host.modal_scrim
                    .painted()
                    .is_some_and(|scrim| scrim.settled),
                "the restore prompt sits on a settled scrim"
            );
            handle_mux_command(
                host,
                MuxCommand::NewTab,
                keybind::Action::NewTab,
                "/bin/sh",
                &[],
            );
            assert_eq!(host.session_prompt.as_ref().unwrap().buffer, "session-1");
            assert_eq!(
                attach_log::live_snapshot().unwrap().sessions.len(),
                before,
                "popup must precede creation"
            );
            let popup = frame(host);
            assert_ne!(plain, popup, "popup must be painted");
            if let Some(dir) = std::env::var_os("SESSION_NAMING_ARTIFACT_DIR") {
                std::fs::create_dir_all(&dir).unwrap();
                let size = host.window.inner_size();
                write_present_png(
                    &PathBuf::from(dir).join("new-session.png"),
                    &popup,
                    size.width,
                    size.height,
                )
                .unwrap();
            }
            session_prompt::dispatch_key(host, &Key::Named(NamedKey::Escape), false);
            assert!(host.session_prompt.is_none());
            assert_eq!(frame(host), plain, "cancel must remove popup pixels");
            assert_eq!(attach_log::live_snapshot().unwrap().sessions.len(), before);
            session_prompt::create_pane(host, None);
            session_prompt::dispatch_key(host, &Key::Character("reviewer".into()), false);
            session_prompt::dispatch_key(host, &Key::Named(NamedKey::Enter), false);
            assert!(host.session_prompt.is_none(), "creation failed");
            let pane = host.mux.focused_id();
            let session = host.mux.attach_session_of(pane).unwrap().to_string();
            let snapshot = attach_log::live_snapshot().unwrap();
            let live = snapshot
                .sessions
                .iter()
                .find(|s| s.name == "reviewer")
                .unwrap();
            assert_eq!(live.agent_id.as_deref(), Some("reviewer"));
            let child = live.windows[0].panes[0].child_pid;
            assert_eq!(host.mux.tab_count(), 2);
            begin_pane_rename(host);
            session_prompt::dispatch_key(host, &Key::Named(NamedKey::Backspace), false);
            session_prompt::dispatch_key(host, &Key::Named(NamedKey::Enter), false);
            assert!(
                host.session_prompt
                    .as_ref()
                    .and_then(|prompt| prompt.error.as_deref())
                    .is_some_and(|error| error.contains("empty")),
                "an empty name must keep the popup open"
            );
            session_prompt::finish(host, false);
            begin_pane_rename(host);
            session_prompt::dispatch_key(host, &Key::Character("Bad Name".into()), false);
            session_prompt::dispatch_key(host, &Key::Named(NamedKey::Enter), false);
            assert!(
                host.session_prompt.is_none(),
                "a pane label keeps its case and spaces"
            );
            let labeled = attach_log::live_snapshot().unwrap();
            let labeled = labeled
                .sessions
                .iter()
                .find(|session| session.name == "Bad Name")
                .unwrap();
            assert_eq!(labeled.agent_id.as_deref(), Some("bad-name"));
            assert_eq!(labeled.windows[0].panes[0].child_pid, child);
            begin_pane_rename(host);
            session_prompt::dispatch_key(host, &Key::Character("astra-spaces".into()), false);
            session_prompt::dispatch_key(host, &Key::Named(NamedKey::Enter), false);
            assert!(host.session_prompt.is_none());
            assert_eq!(host.mux.focused_id(), pane);
            assert_eq!(host.mux.attach_session_of(pane), Some(session.as_str()));
            let snapshot = attach_log::live_snapshot().unwrap();
            let renamed = snapshot
                .sessions
                .iter()
                .find(|s| s.name == "astra-spaces")
                .unwrap();
            assert_eq!(renamed.agent_id.as_deref(), Some("astra-spaces"));
            assert_eq!(renamed.windows[0].panes[0].child_pid, child);
            // The new-space flow asks for the first session name before any spawn.
            session_prompt::create_space(host, "work".into());
            assert_eq!(host.session_prompt.as_ref().unwrap().buffer, "work-1");
            session_prompt::finish(host, false);
            assert!(!space_json_exists("work"));
            let before = attach_log::live_snapshot().unwrap().sessions.len();
            for axis in [None, Some(prismattyc_mux::Axis::Horizontal)] {
                session_prompt::create_pane(host, axis);
                session_prompt::dispatch_key(host, &Key::Named(NamedKey::Tab), false);
                session_prompt::dispatch_key(host, &Key::Named(NamedKey::Enter), false);
                assert!(host.session_prompt.is_none());
                assert!(host.mux.attach_session_of(host.mux.focused_id()).is_none());
                assert!(host.mux.is_retained_local_terminal(host.mux.focused_id()));
                assert_eq!(attach_log::live_snapshot().unwrap().sessions.len(), before);
            }
            config::save_preference(
                &config::config_path(),
                "session_naming",
                toml_edit::value("auto"),
            )
            .unwrap();
            for (index, axis) in [None, Some(prismattyc_mux::Axis::Horizontal)]
                .into_iter()
                .enumerate()
            {
                session_prompt::create_pane(host, axis);
                assert!(
                    host.session_prompt.is_none(),
                    "automatic creation must not leave a dialog"
                );
                assert!(host.mux.attach_session_of(host.mux.focused_id()).is_some());
                assert_eq!(
                    attach_log::live_snapshot().unwrap().sessions.len(),
                    before + index + 1
                );
            }
            config::save_preference(
                &config::config_path(),
                "session_naming",
                toml_edit::value("ask"),
            )
            .unwrap();
            session_prompt::create_pane(host, None);
            assert!(host.session_prompt.is_some());
            session_prompt::finish(host, false);
            // A view with blank shells parks intact under a stable Space owner.
            host.mux.space_id = Some("owner-one".into());
            let layout = host.mux.tab_layouts();
            let focused = host.mux.focused_id();
            let local_pids: Vec<_> = host
                .mux
                .tab_panes()
                .iter()
                .flat_map(|(_, panes)| panes)
                .filter(|pane| host.mux.is_retained_local_terminal(**pane))
                .map(|pane| (*pane, host.mux.pane(*pane).unwrap().child_pid()))
                .collect();
            assert!(!local_views::switch(host, Some("owner-two".into())).unwrap());
            assert!(!local_views::has_local(&host.mux));
            assert_eq!(host.mux.pane_count(), 1);
            local_views::drain(host, Instant::now() + Duration::from_secs(1));
            assert!(local_views::switch(host, Some("owner-one".into())).unwrap());
            assert_eq!(host.mux.tab_layouts(), layout);
            assert_eq!(host.mux.focused_id(), focused);
            for (pane, pid) in local_pids {
                assert_eq!(host.mux.pane(pane).unwrap().child_pid(), pid);
            }
            self.completed = true;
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
        ..Default::default()
    };
    let app = App::new(cli, config, None, event_loop.create_proxy()).unwrap();
    let mut proof = NamingProof {
        app,
        completed: false,
    };
    event_loop.run_app(&mut proof).unwrap();
    assert!(proof.completed);
    std::fs::write(std::env::var_os(RESULT_ENV).unwrap(), b"complete").unwrap();
}

/// The daily update check, run through a stand-in `pmux`, shows one notice in a real window
/// and does not repeat it when the same release is found again.
#[test]
fn update_notice_appears_once_in_a_private_window() {
    if std::env::var_os(CHILD_ENV).is_none() {
        run_in_private_display(
            "render_window_tests::update_notice_appears_once_in_a_private_window",
        );
        return;
    }
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap());
    let fake = runtime.join("fake-pmux");
    crate::test_support::write_script(
        &fake,
        "#!/bin/sh\nprintf '{\"installed\":\"0.3.67\",\"available\":\"9.9.9\",\"update_available\":true}'\n",
        "755",
    );
    std::env::set_var("PMUX", &fake);

    struct NoticeProof {
        app: App,
        proxy: EventLoopProxy<UserAction>,
        window: Option<WindowId>,
        plain: Vec<u32>,
        finished: u8,
        completed: bool,
    }
    impl NoticeProof {
        fn notices(&mut self) -> Vec<String> {
            let host = self.app.windows.get_mut(&self.window.unwrap()).unwrap();
            host.bell_toasts
                .iter()
                .filter(|toast| toast.status == Some(ToastKind::Notice))
                .map(|toast| toast.label.clone())
                .collect()
        }
    }
    impl ApplicationHandler<UserAction> for NoticeProof {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            let id = self.app.open_window(event_loop, false).unwrap();
            self.window = Some(id);
            self.plain = frame(self.app.windows.get_mut(&id).unwrap());
            update_check::start_check(self.proxy.clone());
        }
        fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserAction) {
            let finished = matches!(event, UserAction::UpdateCheckFinished { .. });
            self.app.user_event(event_loop, event);
            if !finished {
                return;
            }
            self.finished += 1;
            let notices = self.notices();
            let host = self.app.windows.get_mut(&self.window.unwrap()).unwrap();
            if self.finished == 1 {
                assert_eq!(
                    notices.len(),
                    1,
                    "the first find shows a notice: {notices:?}"
                );
                assert!(notices[0].contains("9.9.9"), "{notices:?}");
                let shown = frame(host);
                assert_ne!(shown, self.plain, "the notice must be painted");
                if let Some(dir) = std::env::var_os("NOTICE_ARTIFACT_DIR") {
                    std::fs::create_dir_all(&dir).unwrap();
                    let size = host.window.inner_size();
                    write_present_png(
                        &PathBuf::from(dir).join("update-notice.png"),
                        &shown,
                        size.width,
                        size.height,
                    )
                    .unwrap();
                }
                // A click on the notice asks for one confirm to restart the pmux server.
                let toast = &host.bell_toasts[0];
                let (x, y, w, h) = bell_toast_rect(host, toast).expect("the notice has a chip");
                // A driver finds the same chip in the app's change lines.
                assert_eq!(
                    ui_events::snapshot(host)["toasts"],
                    serde_json::json!([{"kind": "notice", "opens_update": true, "rect": [x, y, w, h]}])
                );
                host.pointer_px = Some(((x + w / 2) as f64, (y + h / 2) as f64));
                assert!(handle_bell_toast_click(host, MouseButton::Left));
                assert!(
                    host.bell_toasts.is_empty(),
                    "the click dismisses the notice"
                );
                assert!(
                    matches!(
                        host.toast_update_action.take(),
                        Some(update_flow::Action::StartOneConfirm)
                    ),
                    "the click asks for one confirm to restart the pmux server"
                );
                update_check::start_check(self.proxy.clone());
            } else {
                // The toast was cleared above, so a repeat announcement would bring it back.
                assert!(
                    notices.is_empty(),
                    "the same release came back: {notices:?}"
                );
                assert_eq!(
                    host.status_history.newest_first().count(),
                    1,
                    "the same release is announced once"
                );
                self.completed = true;
                self.app.windows.clear();
                event_loop.exit();
            }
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
        // The notice is shown only while automatic checks are on. This fixture
        // starts each check itself and never drives the timer.
        automatic_update_checks: Some(true),
        ..Default::default()
    };
    let app = App::new(cli, config, None, event_loop.create_proxy()).unwrap();
    let mut proof = NoticeProof {
        proxy: event_loop.create_proxy(),
        app,
        window: None,
        plain: Vec::new(),
        finished: 0,
        completed: false,
    };
    event_loop.run_app(&mut proof).unwrap();
    assert!(proof.completed);
    std::fs::write(std::env::var_os(RESULT_ENV).unwrap(), b"complete").unwrap();
}

/// Issue #139: a press on the Graphite Space dropdown opens the picker, and
/// the `+` and command field reach their actions the same way.
#[test]
fn graphite_tabs_bar_clicks_open_their_actions() {
    if std::env::var_os(CHILD_ENV).is_none() {
        run_in_private_display("render_window_tests::graphite_tabs_bar_clicks_open_their_actions");
        return;
    }

    struct ClickProof {
        app: App,
        completed: bool,
    }
    impl ApplicationHandler<UserAction> for ClickProof {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            let id = self.app.open_window(event_loop, false).unwrap();
            let host = self.app.windows.get_mut(&id).unwrap();
            assert!(
                host.mux.geom().chrome.graphite,
                "default chrome is Graphite"
            );
            assert_ne!(host.spacing.layout, config::LayoutMode::Sidebar);
            frame(host);
            let stride = host.window.inner_size().width as usize;
            let find = |host: &HostState, want: mux::StripHit| -> (usize, usize) {
                let geom = host.mux.geom();
                let top = geom.tab_strip_y();
                let bottom = top.saturating_add(geom.top_chrome_px);
                for y in top..bottom {
                    for x in 0..stride {
                        if host
                            .mux
                            .tab_strip_hit(x, y, stride, reserve_strip_end(host))
                            == Some(want)
                        {
                            return (x, y);
                        }
                    }
                }
                panic!("tabs bar missing {want:?}");
            };
            let press = |host: &mut HostState, at: (usize, usize), action: keybind::Action| {
                host.pointer_px = Some((at.0 as f64 + 0.5, at.1 as f64 + 0.5));
                host.tab_rename = None;
                assert_eq!(
                    handle_strip_click(host, MouseButton::Left),
                    StripClickResult::Action(action),
                    "{action:?}"
                );
                assert_eq!(
                    dispatch_strip_action(host, action, "/bin/cat", &[]),
                    Dispatch::Handled,
                    "{action:?}"
                );
            };

            let space = find(host, mux::StripHit::SpaceMenu);
            press(host, space, keybind::Action::OpenSpace);
            assert!(
                host.space_picker
                    .as_ref()
                    .is_some_and(|picker| picker.kind == palette::SpacePickerKind::Open),
                "Space dropdown must open the space picker"
            );
            assert!(host.palette.is_none());
            frame(host);
            let (panel_x, panel_y, panel_w, panel_h) = {
                let layout = host
                    .palette_layout
                    .as_ref()
                    .expect("open picker paints a palette");
                (
                    layout.panel_x,
                    layout.panel_y,
                    layout.panel_w,
                    layout.panel_h,
                )
            };
            let (width, height) = (
                host.window.inner_size().width as usize,
                host.window.inner_size().height as usize,
            );
            let (left, top) = space_picker_anchor(host).expect("bars layout anchors the picker");
            assert_eq!(panel_x, left.min(width.saturating_sub(panel_w)));
            assert_eq!(panel_y, top.min(height.saturating_sub(panel_h)));
            host.space_picker = None;
            host.palette_layout = None;

            let command = find(host, mux::StripHit::Command);
            press(host, command, keybind::Action::CommandPalette);
            assert!(
                host.palette.is_some(),
                "command field must open the palette"
            );
            assert!(host.space_picker.is_none());
            host.palette = None;
            host.palette_layout = None;

            let tabs = host.mux.tab_count();
            let plus = find(host, mux::StripHit::NewTab);
            press(host, plus, keybind::Action::NewTab);
            assert!(
                host.session_prompt.is_some() || host.mux.tab_count() > tabs,
                "+ must start a new tab"
            );
            assert!(host.space_picker.is_none());
            assert!(host.palette.is_none());

            self.completed = true;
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
    let mut proof = ClickProof {
        app,
        completed: false,
    };
    event_loop.run_app(&mut proof).unwrap();
    assert!(proof.completed);
    std::fs::write(std::env::var_os(RESULT_ENV).unwrap(), b"complete").unwrap();
}

/// Opt-in release measurement using this fixture's private display and panes.
/// Run the real-window test with PRISMATTYC_TEST_BORDER_BENCH=1 and --nocapture.
/// This measures raster work; it does not measure input-to-display latency.
fn measure_border_frame_cost(host: &mut HostState) {
    let first = host.mux.focused_id();
    verify_split_panes(host, first);
    host.window_focused = false; // Freeze activity dots; isolate the border.
    host.last_focused = host.mux.focused_id();
    host.light_cycle = false; // Start sweeps explicitly, without focus changes.
    host.light_cycle_ms = 5_000_000;
    let mut pixels = frame(host);
    for trial in 0..5 {
        // Alternate order to reduce cache/order bias between repeats.
        for case in if trial % 2 == 0 {
            [0, 1, 2, 3]
        } else {
            [3, 2, 1, 0]
        } {
            let animated = case & 1 != 0;
            let output = case & 2 != 0;
            let mut times = Vec::new();
            let mut cells = 0;
            let mut damage_pixels = 0;
            for iteration in 0..160 {
                host.border_anim = animated.then(|| {
                    Instant::now() - Duration::from_millis(((iteration % 16) + 1) * 250_000)
                });
                host.last_cycle_step = (iteration % 16) as u8;
                if output {
                    let _ = host.mux.focused_mut().emulator.feed(if iteration % 2 == 0 {
                        b"\x1b[2;1Hworkload A\x1b[?25l"
                    } else {
                        b"\x1b[2;1Hworkload B\x1b[?25l"
                    });
                }
                let size = host.window.inner_size();
                let started = Instant::now();
                let damage = rasterize_frame(host, &mut pixels, size.width, size.height, true);
                let elapsed = started.elapsed().as_nanos() as u64;
                if iteration >= 32 {
                    times.push(elapsed);
                    cells += host.render_frame.cells_painted;
                    damage_pixels += match damage {
                        FrameDamage::Full => size.width as u64 * size.height as u64,
                        FrameDamage::Rects(rects) => {
                            rects.iter().map(|r| r.width as u64 * r.height as u64).sum()
                        }
                    };
                }
            }
            times.sort_unstable();
            eprintln!(
                "BORDER_BENCH {}",
                serde_json::json!({
                    "trial": trial, "animated": animated, "output": output,
                    "frames": times.len(), "raster_p50_ns": times[times.len()/2],
                    "raster_p95_ns": times[times.len()*95/100],
                    "cells_per_frame": cells / times.len() as u64,
                    "damage_pixels_per_frame": damage_pixels / times.len() as u64,
                })
            );
        }
    }
}

/// Closing the floated tab from the strip, or detaching that view, drops the
/// saved overlay. Closing an earlier tab keeps the overlay and moves its
/// saved slot with that tab. A later open must not float a pane at the old
/// index.
#[test]
fn strip_close_and_detach_drop_the_saved_overlay() {
    const NAME: &str = "render_window_tests::strip_close_and_detach_drop_the_saved_overlay";
    if std::env::var_os(CHILD_ENV).is_none() {
        run_in_private_display(NAME);
        return;
    }
    struct Proof {
        app: App,
        completed: bool,
    }
    impl ApplicationHandler<UserAction> for Proof {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            let id = self.app.open_window(event_loop, false).unwrap();
            let host = self.app.windows.get_mut(&id).unwrap();
            lift_overlay_on_the_open_tab(host);
            let slot = host.mux.selected_tab_index();
            assert_eq!(
                super::close_tab_from_strip(host, slot),
                super::StripClickResult::Handled
            );
            assert_closed_overlay_stays_down(host);

            lift_overlay_on_the_open_tab(host);
            assert!(
                !super::handle_mux_command(
                    host,
                    super::MuxCommand::Detach,
                    keybind::Action::Detach,
                    "/bin/cat",
                    &[],
                ),
                "detaching an extra tab stays in the window"
            );
            assert_closed_overlay_stays_down(host);

            lift_overlay_on_the_open_tab(host);
            let floated = host.mux.selected_tab_index();
            assert!(host.mux.select_tab(0).unwrap());
            assert!(host.mux.floated_pane().is_none());
            assert_eq!(
                host.mux.floated_window_slot(),
                Some(u32::try_from(floated).unwrap()),
                "leaving the tab keeps its overlay slot"
            );
            assert_eq!(
                super::close_tab_from_strip(host, floated),
                super::StripClickResult::Handled
            );
            assert_closed_overlay_stays_down(host);

            lift_overlay_on_the_open_tab(host);
            let before = host
                .mux
                .floated_window_slot()
                .expect("the overlay names its tab");
            assert!(before > 0, "the overlay starts on a later tab");
            assert_eq!(
                super::close_tab_from_strip(host, 0),
                super::StripClickResult::Handled
            );
            let after = host
                .mux
                .floated_window_slot()
                .expect("closing an earlier tab leaves the overlay up");
            assert!(after < before, "closing an earlier tab moves the overlay");
            let records = prismattyc_mux::load_floats(&prismattyc_mux::spaces_dir()).unwrap();
            assert_eq!(records.floats.len(), 1, "the surviving overlay stays saved");
            assert_eq!(
                records.floats[0].window_slot, after,
                "the saved overlay follows the tab"
            );
            let pane = host
                .mux
                .floated_pane()
                .expect("the overlay stays on the surviving tab");
            assert!(host.mux.dock_float().unwrap());
            assert!(
                host.mux.restore_space_float("work", &records).unwrap(),
                "reopening restores the same pane"
            );
            assert_eq!(host.mux.floated_pane(), Some(pane));

            self.completed = true;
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
        ..Default::default()
    };
    let app = App::new(cli, config, None, event_loop.create_proxy()).unwrap();
    let mut proof = Proof {
        app,
        completed: false,
    };
    event_loop.run_app(&mut proof).unwrap();
    assert!(proof.completed);
    std::fs::write(std::env::var_os(RESULT_ENV).unwrap(), b"complete").unwrap();
}

/// The floating pane's Dock is within reach: the key floats the focused
/// pane, a drag moves it, its title-row Dock button docks it, the tile's menu
/// offers Dock while the floating pane had focus, and after a reopen restores
/// the saved overlay the key docks it again. Each dock drops the saved record.
#[test]
fn a_floating_pane_docks_from_its_button_menu_and_key_after_a_reopen() {
    const NAME: &str =
        "render_window_tests::a_floating_pane_docks_from_its_button_menu_and_key_after_a_reopen";
    if std::env::var_os(CHILD_ENV).is_none() {
        run_in_private_display(NAME);
        return;
    }
    struct Proof {
        app: App,
        completed: bool,
    }
    fn float_key(host: &mut HostState) {
        assert!(!super::handle_mux_command(
            host,
            super::MuxCommand::FloatPane,
            keybind::Action::FloatPane,
            "/bin/cat",
            &[],
        ));
    }
    fn saved() -> usize {
        prismattyc_mux::load_floats(&prismattyc_mux::spaces_dir())
            .unwrap()
            .floats
            .len()
    }
    fn slot_of(host: &HostState, pane: PaneId) -> graphite::Rect {
        let geom = host.mux.geom();
        let (_, rect) = host
            .mux
            .rects()
            .find(|(id, _)| *id == pane)
            .expect("the pane is laid out");
        let (x, y, width, height) = geom.pane_slot_px(rect);
        graphite::Rect::new(x, y, width, height)
    }
    impl ApplicationHandler<UserAction> for Proof {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            let id = self.app.open_window(event_loop, false).unwrap();
            let host = self.app.windows.get_mut(&id).unwrap();
            host.space_rail.set_current(Some("work".into()));
            host.mux.new_tab("/bin/cat", &[]).unwrap();
            let left = host.mux.focused_id();
            let right = host
                .mux
                .split_focused("/bin/cat", &[], prismattyc_mux::Axis::Horizontal, 0.5)
                .unwrap();
            assert!(host.mux.focus(right) || host.mux.focused_id() == right);

            // The key floats the focused pane, and the overlay is saved.
            float_key(host);
            assert_eq!(host.mux.floated_pane(), Some(right));
            assert_eq!(saved(), 1);

            // A drag on the overlay moves it and keeps its size.
            let before = slot_of(host, right);
            let (x, y) = (before.x + before.w / 2, before.y + before.h / 2);
            assert!(host.mux.begin_float_drag(x, y));
            let cell = host.mux.geom().cell_w.max(1);
            host.mux
                .update_float_drag(x.saturating_sub(4 * cell), y)
                .unwrap();
            assert!(host.mux.end_float_drag());
            let moved = slot_of(host, right);
            assert_ne!(
                (moved.x, moved.y),
                (before.x, before.y),
                "the drag moves it"
            );
            assert_eq!(
                (moved.w, moved.h),
                (before.w, before.h),
                "the drag keeps its size"
            );

            // The Dock button in its title row docks it.
            let button = graphite::pane_dock_rect(host.mux.geom().chrome, moved)
                .expect("the floating pane shows a Dock button");
            host.pointer_px = Some((
                (button.x + button.w / 2) as f64,
                (button.y + button.h / 2) as f64,
            ));
            assert!(super::handle_dock_button_press(host, MouseButton::Left));
            assert_eq!(host.mux.floated_pane(), None, "the button docks the pane");
            assert_eq!(saved(), 0, "docking drops the saved overlay");

            // With the floating pane focused, a right-click on the tile still
            // offers Dock, and choosing it docks the floating pane.
            assert!(host.mux.focus(right) || host.mux.focused_id() == right);
            float_key(host);
            assert_eq!(host.mux.floated_pane(), Some(right));
            assert!(host.mux.focus(left));
            super::open_context_menu(host, super::ContextMenuTarget::Pane(left));
            host.context_menu_float = Some(right);
            let (_, rows) = super::context_menu_rows(host).expect("the pane menu");
            assert_eq!(rows[super::FLOAT_MENU_ROW].name, "Dock pane");
            assert!(
                !rows[super::FLOAT_MENU_ROW].chord_label.is_empty(),
                "the row names its key binding"
            );
            let _ = super::apply_pane_context_action(
                host,
                left,
                super::PaneContextAction::Float,
                "/bin/cat",
                &[],
            );
            assert_eq!(
                host.mux.floated_pane(),
                None,
                "the tile's menu docks the float"
            );
            assert_eq!(saved(), 0);

            // Reopen: the saved overlay comes back, and the key docks it.
            assert!(host.mux.focus(right) || host.mux.focused_id() == right);
            float_key(host);
            let records = prismattyc_mux::load_floats(&prismattyc_mux::spaces_dir()).unwrap();
            assert!(host.mux.dock_float().unwrap());
            assert!(
                host.mux.restore_space_float("work", &records).unwrap(),
                "reopening restores the overlay"
            );
            assert_eq!(host.mux.floated_pane(), Some(right));
            assert!(host.mux.focus(left));
            float_key(host);
            assert_eq!(
                host.mux.floated_pane(),
                None,
                "the key docks the restored overlay from the tile"
            );
            assert_eq!(saved(), 0);

            self.completed = true;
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
        ..Default::default()
    };
    let app = App::new(cli, config, None, event_loop.create_proxy()).unwrap();
    let mut proof = Proof {
        app,
        completed: false,
    };
    event_loop.run_app(&mut proof).unwrap();
    assert!(proof.completed);
    std::fs::write(std::env::var_os(RESULT_ENV).unwrap(), b"complete").unwrap();
}

fn lift_overlay_on_the_open_tab(host: &mut HostState) {
    host.space_rail.set_current(Some("work".into()));
    host.mux.new_tab("/bin/cat", &[]).unwrap();
    let right = host
        .mux
        .split_focused("/bin/cat", &[], prismattyc_mux::Axis::Horizontal, 0.5)
        .unwrap();
    assert!(
        host.mux.toggle_float(right).unwrap(),
        "the split pane floats"
    );
    let slot = host
        .mux
        .floated_window_slot()
        .expect("the overlay names its tab");
    assert_eq!(slot as usize, host.mux.selected_tab_index());
    super::store_current_float(host);
    let records = prismattyc_mux::load_floats(&prismattyc_mux::spaces_dir()).unwrap();
    assert_eq!(records.floats.len(), 1, "the overlay is saved");
    assert_eq!(records.floats[0].window_slot, slot);
}

/// A floating pane's body covers a tiled heading, and a press there hits the
/// float. The single pane, the remaining tile, and the float each size their
/// PTY to the visible grid, below the heading.
#[test]
fn a_floating_pane_covers_the_tiled_heading_under_it() {
    const NAME: &str = "render_window_tests::a_floating_pane_covers_the_tiled_heading_under_it";
    if std::env::var_os(CHILD_ENV).is_none() {
        run_in_private_display(NAME);
        return;
    }
    struct Proof {
        app: App,
        completed: bool,
    }
    impl ApplicationHandler<UserAction> for Proof {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            let id = self.app.open_window(event_loop, false).unwrap();
            let host = self.app.windows.get_mut(&id).unwrap();
            assert!(
                host.mux.geom().chrome.graphite,
                "the default chrome draws pane headings"
            );
            assert_grid_starts_below_the_heading(host);

            let _top = host.mux.focused_id();
            let bottom = host
                .mux
                .split_focused("/bin/cat", &[], prismattyc_mux::Axis::Vertical, 0.5)
                .unwrap();
            assert!(host.mux.focus(bottom));
            let corner = host
                .mux
                .split_focused("/bin/cat", &[], prismattyc_mux::Axis::Horizontal, 0.5)
                .unwrap();
            let cols = host.mux.cols();
            let rows = host.mux.rows();
            // A first placement lets the remaining tiles reflow. The lower
            // tile's heading is then covered by the float's body.
            assert!(host
                .mux
                .float_pane(
                    corner,
                    prismattyc_mux::CellRect {
                        col: 0,
                        row: 0,
                        cols: cols / 2,
                        rows: rows / 3,
                    },
                )
                .unwrap());
            let geom = host.mux.geom();
            let header = geom.chrome.pane_header();
            let lower = host
                .mux
                .panes_and_rects()
                .filter(|(pane, _, _)| *pane != corner)
                .max_by_key(|(_, _, rect)| geom.pane_slot_px(*rect).1)
                .map(|(pane, _, rect)| (pane, rect))
                .expect("a tiled pane remains");
            let (tx, ty, tw, _) = geom.pane_slot_px(lower.1);
            let origin_y = geom.window_pad + geom.slack_y + geom.chrome_top();
            let target_y = ty + header / 2;
            let slot_y = target_y.saturating_sub(header + geom.inner_pad + geom.cell_h);
            let row = slot_y.saturating_sub(origin_y) / geom.cell_h.max(1);
            let col =
                (tx.saturating_sub(geom.window_pad + geom.chrome_left())) / geom.cell_w.max(1);
            assert!(host
                .mux
                .float_pane(
                    corner,
                    prismattyc_mux::CellRect {
                        col,
                        row,
                        cols: (tw / geom.cell_w.max(1) / 2).max(8),
                        rows: (rows / 3).max(6),
                    },
                )
                .unwrap());
            let tiled = lower.0;
            assert!(host.mux.focus(tiled));
            assert_grid_starts_below_the_heading(host);

            let geom = host.mux.geom();
            let header = geom.chrome.pane_header();
            assert!(header >= 8, "the heading is a real strip");
            let float_rect = host
                .mux
                .rects()
                .find(|(pane, _)| *pane == corner)
                .map(|(_, rect)| rect)
                .unwrap();
            let tile_rect = host
                .mux
                .rects()
                .find(|(pane, _)| *pane == tiled)
                .map(|(_, rect)| rect)
                .unwrap();
            let (fx, fy, fw, fh) = geom.pane_slot_px(float_rect);
            let (fcx, fcy, fcw, fch) = geom.pane_content_px(float_rect);
            let (tx, ty, tw, _) = geom.pane_slot_px(tile_rect);
            let overlap =
                (fx.max(tx)..fx.saturating_add(fw).min(tx.saturating_add(tw))).find(|x| {
                    let y = ty + header / 2;
                    *x >= fx
                        && *x < fx + fw
                        && y >= fcy
                        && y < fcy + fch
                        && y >= ty
                        && y < ty + header
                });
            let Some(x) = overlap else {
                panic!(
                    "float slot {fx},{fy} {fw}x{fh} content y {fcy} did not cover tile heading at {tx},{ty} header {header}"
                );
            };
            let y = ty + header / 2;
            let pixels = frame(host);
            let stride = host.window.inner_size().width as usize;
            let at = |x: usize, y: usize| pixels[y * stride + x];
            let channel = |pixel: u32, shift: u32| ((pixel >> shift) & 0xff) as i32;
            let distance = |left: u32, right: u32| {
                (0..3)
                    .map(|index| {
                        (channel(left, index * 8) - channel(right, index * 8)).unsigned_abs()
                    })
                    .sum::<u32>()
            };
            let outside = (tx..tx + tw).find(|px| *px + 4 < fx || *px >= fx + fw + 4);
            let Some(ref_x) = outside else {
                panic!("the tiled heading is completely inside the float");
            };
            let heading = at(ref_x, y);
            let body = at(fx + fw / 2, fy + fh - 8);
            assert!(
                distance(heading, body) > 12,
                "heading {heading:#x} and float body {body:#x} are too close to compare"
            );
            let mut closer_to_float = 0u32;
            let mut closer_to_heading = 0u32;
            for sample_x in fx.max(tx) + 8
                ..fx.saturating_add(fw)
                    .min(tx.saturating_add(tw))
                    .saturating_sub(8)
            {
                if !(y >= fcy && y < fcy + fch) {
                    continue;
                }
                let sample = at(sample_x, y);
                if distance(sample, body) + 20 < distance(sample, heading) {
                    closer_to_float += 1;
                } else if distance(sample, heading) + 20 < distance(sample, body) {
                    closer_to_heading += 1;
                }
            }
            assert!(
                closer_to_float > closer_to_heading,
                "the tiled heading was drawn over the floating pane ({closer_to_heading} heading pixels, {closer_to_float} float pixels)"
            );
            // The tab bar and the status line sit above the pane grid and are
            // painted before floating panes. Their rows stay above the float,
            // and a content row of the float is not a copy of either strip.
            let tab_top = geom.tab_strip_y();
            let tab_h = geom.top_chrome_px;
            let status_h = geom.pane_header_px;
            assert!(tab_h >= 8, "the tab bar is a real strip");
            assert!(status_h >= 8, "the status line is a real strip");
            let status_top = tab_top + tab_h;
            let chrome_bottom = status_top + status_h;
            assert!(
                fy >= chrome_bottom,
                "the floating pane starts under the status line (top {fy}, chrome ends {chrome_bottom})"
            );
            let luma = |pixel: u32| {
                channel(pixel, 16) as u32 + channel(pixel, 8) as u32 + channel(pixel, 0) as u32
            };
            let strip_has_ink = |y0: usize, y1: usize, name: &str| {
                let ink = (y0..y1)
                    .any(|sample_y| (0..stride).any(|sample_x| luma(at(sample_x, sample_y)) > 180));
                assert!(ink, "{name} was not painted");
            };
            strip_has_ink(tab_top, tab_top + tab_h, "the tab bar");
            strip_has_ink(status_top, chrome_bottom, "the status line");
            let row_gap = |chrome_y: usize, float_y: usize| {
                let width = fcw.max(1) as u32;
                let sum: u32 = (fcx..fcx.saturating_add(fcw))
                    .map(|sample_x| distance(at(sample_x, chrome_y), at(sample_x, float_y)))
                    .sum();
                sum / width
            };
            let float_row = fcy + fch / 2;
            assert!(
                row_gap(tab_top + tab_h / 2, float_row) > 4,
                "the tab bar was drawn across the floating pane"
            );
            assert!(
                row_gap(status_top + status_h / 2, float_row) > 4,
                "the status line was drawn across the floating pane"
            );
            assert_eq!(host.mux.pane_at_px(x, y), Some(corner));
            assert_ne!(
                super::pane_handle_hit(host, x, y),
                Some(tiled),
                "a tiled heading under the float must not take the click"
            );
            let cell = super::cell_at_position(
                winit::dpi::PhysicalPosition::new(x as f64 + 0.5, y as f64 + 0.5),
                &host.font,
                &host.mux,
            );
            assert_ne!(
                cell.map(|(pane, _, _)| pane),
                Some(tiled),
                "a click on the float must not land on the tiled pane under it"
            );
            let body_cell = super::cell_at_position(
                winit::dpi::PhysicalPosition::new((fx + fw / 2) as f64, (fcy + fch / 2) as f64),
                &host.font,
                &host.mux,
            );
            assert_eq!(body_cell.map(|(pane, _, _)| pane), Some(corner));
            if std::env::var_os("PRISMATTYC_LAYER_DUMP").is_some() {
                dump_frame_png(
                    std::path::Path::new("/tmp/float-after.png"),
                    stride,
                    pixels.len() / stride,
                    &pixels,
                );
            }
            self.completed = true;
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
        ..Default::default()
    };
    let app = App::new(cli, config, None, event_loop.create_proxy()).unwrap();
    let mut proof = Proof {
        app,
        completed: false,
    };
    event_loop.run_app(&mut proof).unwrap();
    assert!(proof.completed);
    std::fs::write(std::env::var_os(RESULT_ENV).unwrap(), b"complete").unwrap();
}

fn assert_grid_starts_below_the_heading(host: &HostState) {
    let geom = host.mux.geom();
    let header = geom.chrome.pane_header();
    for (pane, runtime, rect) in host.mux.panes_and_rects() {
        let (cols, rows) = geom.content_cells(rect);
        assert_eq!(
            (runtime.cols, runtime.rows),
            (cols, rows),
            "pane {pane} PTY size must equal the visible grid"
        );
        let (_, slot_y, _, _) = geom.pane_slot_px(rect);
        let (_, content_y, _, _) = geom.pane_content_px(rect);
        assert!(
            content_y >= slot_y + header,
            "pane {pane} first row starts inside the heading"
        );
    }
}

fn dump_frame_png(path: &std::path::Path, width: usize, height: usize, pixels: &[u32]) {
    let file = std::fs::File::create(path).unwrap();
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), width as u32, height as u32);
    encoder.set_color(png::ColorType::Rgba);
    let mut writer = encoder.write_header().unwrap();
    let mut bytes = Vec::with_capacity(pixels.len() * 4);
    for pixel in pixels {
        bytes.extend_from_slice(&[
            (pixel >> 16) as u8,
            (pixel >> 8) as u8,
            *pixel as u8,
            (pixel >> 24) as u8,
        ]);
    }
    writer.write_image_data(&bytes).unwrap();
}

fn assert_closed_overlay_stays_down(host: &mut HostState) {
    assert!(
        host.mux.floated_pane().is_none(),
        "the close docks the overlay"
    );
    let records = prismattyc_mux::load_floats(&prismattyc_mux::spaces_dir()).unwrap();
    assert!(
        records.floats.is_empty(),
        "the closed tab's saved overlay is dropped"
    );
    assert!(!host.mux.apply_open_space_float("work", &records).unwrap());
    assert!(host.mux.floated_pane().is_none());
}
