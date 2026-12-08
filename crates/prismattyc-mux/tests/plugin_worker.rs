// SPDX-License-Identifier: MIT
//! Exercise the private parent protocol against the actual pmuxd executable.

#[allow(dead_code)] // The daemon's own key answer, as its provider gives it.
#[path = "../src/plugins/keys.rs"]
mod keys;
#[path = "../src/plugins/schema.rs"]
mod schema;
#[path = "../src/plugins/wire.rs"]
mod wire;
#[allow(dead_code)] // The child executes the entry point in the built pmuxd.
#[path = "../src/plugins/worker.rs"]
mod worker;
use prismattyc_mux::plugins::Manifest;

const INTERNAL_WORKER_ARG: &str = prismattyc_mux::plugins::INTERNAL_WORKER_ARG;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use pmux_plugin_api::host::pmux::activity::manage;
use pmux_plugin_api::host::pmux::{activity::read, plugin::lifecycle, tool::call};
use pmux_plugin_runtime::ActivityProvider;
use prismattyc_core::activity::{ActivityCursor, ActivityPage};

fn executable() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_pmuxd"))
}

fn schemas() -> BTreeMap<String, wire::CommandSchema> {
    ["poll", "loop", "grow"]
        .into_iter()
        .map(|name| {
            (
                name.into(),
                wire::CommandSchema {
                    input: r#"{"type":"object","additionalProperties":false}"#.into(),
                    output: r#"{"type":"object"}"#.into(),
                },
            )
        })
        .collect()
}

fn context() -> lifecycle::Context {
    lifecycle::Context {
        api_version: pmux_plugin_api::API_VERSION.into(),
        capabilities: vec![
            lifecycle::Capability {
                name: "pmux:activity/read".into(),
                version: "1.3.0".into(),
                available: true,
            },
            lifecycle::Capability {
                name: "pmux:tool/call".into(),
                version: "1.0.0".into(),
                available: true,
            },
        ],
        limits: lifecycle::Limits {
            memory_bytes: 4 * 1024 * 1024,
            result_bytes: 1024 * 1024,
            frame_bytes: 2 * 1024 * 1024,
        },
        role: lifecycle::Role::ToolService,
    }
}

fn request(contribution: &str) -> lifecycle::Message {
    lifecycle::Message::Tool(call::Request {
        id: 9,
        contribution: contribution.into(),
        arguments: "{}".into(),
    })
}

struct Disabled;
impl ActivityProvider for Disabled {
    fn remove_stopped(&mut self, _: u64, _: u64) -> Result<manage::Removal, String> {
        Err("unavailable".into())
    }
    fn endpoints(&mut self) -> Result<Vec<read::Endpoint>, read::Error> {
        Ok(vec![read::Endpoint {
            handle: 3,
            label: "local".into(),
            kind: read::EndpointKind::Local,
            min_interval_ms: 250,
        }])
    }
    fn poll(
        &mut self,
        _: u64,
        _: Option<ActivityCursor>,
        _: u16,
    ) -> Result<ActivityPage, read::Error> {
        Err(read::Error::FeedDisabled)
    }
}

#[test]
fn a_real_daemon_worker_validates_prepares_and_brokers_typed_reads() {
    worker::validate(
        executable(),
        pmux_plugin_fixture::component().to_vec(),
        schemas(),
    )
    .unwrap();
    let worker = worker::PendingWorker::spawn(executable())
        .unwrap()
        .prepare(
            pmux_plugin_fixture::component().to_vec(),
            context(),
            BTreeMap::new(),
            schemas(),
        )
        .unwrap()
        .activate()
        .unwrap();
    let lifecycle::Reply::Tool(reply) = worker.invoke(request("poll"), &mut Disabled).unwrap()
    else {
        panic!("expected tool response");
    };
    assert_eq!(reply.id, 9);
    assert!(reply.is_error);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&reply.json).unwrap(),
        serde_json::json!({"error":"feed-disabled"})
    );
    worker.cancel();
    assert!(worker
        .invoke(request("poll"), &mut Disabled)
        .unwrap_err()
        .to_string()
        .contains("revoked"));
}

#[test]
fn an_infinite_guest_does_not_stall_the_daemon_process() {
    let worker = worker::PendingWorker::spawn(executable())
        .unwrap()
        .prepare(
            pmux_plugin_fixture::component().to_vec(),
            context(),
            BTreeMap::new(),
            schemas(),
        )
        .unwrap()
        .activate()
        .unwrap();
    let start = Instant::now();
    assert!(worker.invoke(request("loop"), &mut Disabled).is_err());
    assert!(start.elapsed() < Duration::from_secs(5));
    assert!(worker.invoke(request("poll"), &mut Disabled).is_err());
}

struct PendingRead {
    entered: mpsc::Sender<()>,
    release: mpsc::Receiver<()>,
}
impl ActivityProvider for PendingRead {
    fn remove_stopped(&mut self, _: u64, _: u64) -> Result<manage::Removal, String> {
        unreachable!()
    }
    fn endpoints(&mut self) -> Result<Vec<read::Endpoint>, read::Error> {
        self.entered.send(()).unwrap();
        self.release.recv().unwrap();
        Err(read::Error::Revoked)
    }
    fn poll(
        &mut self,
        _: u64,
        _: Option<ActivityCursor>,
        _: u16,
    ) -> Result<ActivityPage, read::Error> {
        unreachable!()
    }
}

#[test]
fn revocation_does_not_wait_for_a_pending_host_import_or_publish_its_reply() {
    let worker = Arc::new(
        worker::PendingWorker::spawn(executable())
            .unwrap()
            .prepare(
                pmux_plugin_fixture::component().to_vec(),
                context(),
                BTreeMap::new(),
                schemas(),
            )
            .unwrap()
            .activate()
            .unwrap(),
    );
    let (entered, receive) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let invoking = worker.clone();
    let call = std::thread::spawn(move || {
        invoking.invoke(
            request("poll"),
            &mut PendingRead {
                entered,
                release: wait,
            },
        )
    });
    receive.recv_timeout(Duration::from_secs(2)).unwrap();
    let start = Instant::now();
    worker.cancel();
    assert!(start.elapsed() < Duration::from_secs(1));
    release.send(()).unwrap();
    assert!(call.join().unwrap().is_err());
}

#[test]
fn worker_parent_eof_exits_without_acquiring_a_daemon_lock_or_spawning_a_shell() {
    use std::process::{Command, Stdio};
    let mut child = prismattyc_process::spawn(
        Command::new(executable())
            .arg(INTERNAL_WORKER_ARG)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null()),
    )
    .unwrap();
    drop(child.stdin.take());
    let start = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() > Duration::from_secs(2) {
            let _ = child.kill();
            panic!("orphaned worker survived parent EOF");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(child.wait().unwrap().success());
}

/// The daemon's provider for a view worker's `pmux:keys/actions` and
/// `pmux:keys/bindings` questions, reading the shared config at `config` the
/// way the daemon reads its own.
struct Keymap {
    keys: Option<keys::ViewKeys>,
    config: std::path::PathBuf,
    asked: usize,
    listed: usize,
}
impl ActivityProvider for Keymap {
    fn remove_stopped(&mut self, _: u64, _: u64) -> Result<manage::Removal, String> {
        Err("unavailable".into())
    }
    fn endpoints(&mut self) -> Result<Vec<read::Endpoint>, read::Error> {
        Err(read::Error::NotActivated)
    }
    fn poll(
        &mut self,
        _: u64,
        _: Option<ActivityCursor>,
        _: u16,
    ) -> Result<ActivityPage, read::Error> {
        Err(read::Error::NotActivated)
    }
    fn key_action(
        &mut self,
        view: u64,
        key: pmux_plugin_api::host::pmux::view::frame::Key,
    ) -> Option<String> {
        self.asked += 1;
        keys::worker_answer(self.keys.as_ref(), view, &self.config, &key)
    }
    fn key_bindings(
        &mut self,
        view: u64,
    ) -> Option<Vec<pmux_plugin_api::host::pmux::keys::bindings::Binding>> {
        self.listed += 1;
        keys::worker_bindings(self.keys.as_ref(), view, &self.config)
    }
}

#[test]
fn a_view_worker_asks_the_daemon_keymap_over_the_wire_and_follows_the_config() {
    use pmux_plugin_api::host::pmux::view::frame;
    const VIEW: u64 = 7;
    let manifest = Manifest::parse(include_bytes!(
        "../../pmux-plugin-fixture/package/plugin.toml"
    ))
    .unwrap();
    let viewport = frame::Viewport {
        columns: 8,
        rows: 1,
        pixels: None,
    };
    let offered = |name: &str| lifecycle::Capability {
        name: name.into(),
        version: pmux_plugin_api::CONTRACTS
            .iter()
            .find(|(contract, _)| *contract == name)
            .unwrap()
            .1
            .into(),
        available: true,
    };
    let worker = worker::PendingWorker::spawn(executable())
        .unwrap()
        .prepare(
            pmux_plugin_fixture::component().to_vec(),
            lifecycle::Context {
                capabilities: vec![offered("pmux:view/frame"), offered("pmux:keys/actions")],
                role: lifecycle::Role::View(lifecycle::ViewReference {
                    id: VIEW,
                    contribution: "main".into(),
                    viewport,
                    preferences: frame::Preferences {
                        snapshot: false,
                        motion: true,
                        palette: frame::Palette::Auto,
                        dark_background: None,
                    },
                }),
                ..context()
            },
            BTreeMap::new(),
            schemas(),
        )
        .unwrap()
        .activate()
        .unwrap();
    let directory = std::env::temp_dir().join(format!("plugin-worker-keys-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    let mut keymap = Keymap {
        keys: keys::ViewKeys::new(&manifest, VIEW, "main"),
        config: directory.join("config.toml"),
        asked: 0,
        listed: 0,
    };
    // The fixture view spells the action the keymap gave after an F.
    let press = |keymap: &mut Keymap, c: char| {
        let asked = keymap.asked;
        let reply = worker
            .invoke(
                lifecycle::Message::View(lifecycle::ViewEvent {
                    id: VIEW,
                    event: frame::Event::Key(frame::Key {
                        code: frame::KeyCode::Character(c),
                        modifiers: 0,
                    }),
                }),
                keymap,
            )
            .unwrap();
        assert_eq!(keymap.asked, asked + 1, "the key crossed the worker wire");
        let lifecycle::Reply::Frame(frame) = reply else {
            panic!("expected a frame");
        };
        frame
            .content
            .cells
            .iter()
            .map(|cell| cell.text.as_str())
            .collect::<String>()
            .trim_end()
            .to_owned()
    };

    // No config: the manifest's default binds p.
    assert_eq!(press(&mut keymap, 'p'), "Fping");
    assert_eq!(press(&mut keymap, 'q'), "F", "q is unbound");

    // The config moves the action, and the worker follows without a restart.
    std::fs::write(
        &keymap.config,
        "[key_contexts.\"plugin.org.moonbase.runtime-fixture.main\"]\nping = [\"x\"]\n",
    )
    .unwrap();
    assert_eq!(press(&mut keymap, 'x'), "Fping");
    assert_eq!(press(&mut keymap, 'p'), "F", "the default is replaced");

    // A config that cannot be read gives no actions, not the defaults.
    std::fs::remove_file(&keymap.config).unwrap();
    std::fs::create_dir(&keymap.config).unwrap();
    assert_eq!(press(&mut keymap, 'p'), "F");
    assert_eq!(press(&mut keymap, 'x'), "F");

    worker.cancel();
    std::fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn a_view_worker_reads_the_chords_bound_to_its_actions_over_the_wire() {
    use pmux_plugin_api::host::pmux::view::frame;
    const VIEW: u64 = 9;
    let manifest = Manifest::parse(include_bytes!(
        "../../pmux-plugin-fixture/package/plugin.toml"
    ))
    .unwrap();
    let offered = |name: &str| lifecycle::Capability {
        name: name.into(),
        version: pmux_plugin_api::CONTRACTS
            .iter()
            .find(|(contract, _)| *contract == name)
            .unwrap()
            .1
            .into(),
        available: true,
    };
    let worker = worker::PendingWorker::spawn(executable())
        .unwrap()
        .prepare(
            pmux_plugin_fixture::component().to_vec(),
            lifecycle::Context {
                capabilities: vec![
                    offered("pmux:view/frame"),
                    offered("pmux:keys/actions"),
                    offered("pmux:keys/bindings"),
                ],
                role: lifecycle::Role::View(lifecycle::ViewReference {
                    id: VIEW,
                    contribution: "main".into(),
                    viewport: frame::Viewport {
                        columns: 16,
                        rows: 1,
                        pixels: None,
                    },
                    preferences: frame::Preferences {
                        snapshot: false,
                        motion: true,
                        palette: frame::Palette::Auto,
                        dark_background: None,
                    },
                }),
                ..context()
            },
            BTreeMap::new(),
            schemas(),
        )
        .unwrap()
        .activate()
        .unwrap();
    let directory =
        std::env::temp_dir().join(format!("plugin-worker-bindings-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    let mut keymap = Keymap {
        keys: keys::ViewKeys::new(&manifest, VIEW, "main"),
        config: directory.join("config.toml"),
        asked: 0,
        listed: 0,
    };
    // `?` has no action, so the fixture view spells its bindings after an
    // F: action:chords, with * when the user rebound the action.
    let bindings = |keymap: &mut Keymap| {
        let listed = keymap.listed;
        let reply = worker
            .invoke(
                lifecycle::Message::View(lifecycle::ViewEvent {
                    id: VIEW,
                    event: frame::Event::Key(frame::Key {
                        code: frame::KeyCode::Character('?'),
                        modifiers: 0,
                    }),
                }),
                keymap,
            )
            .unwrap();
        assert_eq!(
            keymap.listed,
            listed + 1,
            "the question crossed the worker wire"
        );
        let lifecycle::Reply::Frame(frame) = reply else {
            panic!("expected a frame");
        };
        frame
            .content
            .cells
            .iter()
            .map(|cell| cell.text.as_str())
            .collect::<String>()
            .trim_end()
            .to_owned()
    };
    let config = keymap.config.clone();
    let write = |entry: &str| {
        std::fs::write(
            &config,
            format!("[key_contexts.\"plugin.org.moonbase.runtime-fixture.main\"]\n{entry}\n"),
        )
        .unwrap()
    };

    assert_eq!(bindings(&mut keymap), "Fping:p", "the manifest default");
    write(r#"ping = ["x", "shift+x"]"#);
    assert_eq!(
        bindings(&mut keymap),
        "Fping:x,shift+x*",
        "rebound, as written"
    );
    write("ping = []");
    assert_eq!(bindings(&mut keymap), "Fping:*", "unbound");
    std::fs::remove_file(&config).unwrap();
    std::fs::create_dir(&config).unwrap();
    assert_eq!(
        bindings(&mut keymap),
        "Fping:*",
        "an unreadable config binds nothing"
    );

    worker.cancel();
    std::fs::remove_dir_all(&directory).unwrap();
}
