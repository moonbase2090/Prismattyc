//! The rollback target through the real server and CLI: a live update starts
//! only when the installation it could go back to is sound, says what
//! protection it ran with, and no install replaces that installation while
//! the update is on trial.
#![cfg(unix)]

mod support;

use std::io::BufRead;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

use prismattyc_mux::update_record::{self, Loaded, Phase, Record};

const VERSION: &str = env!("CARGO_PKG_VERSION");

struct Root(PathBuf);

impl Root {
    fn new(tag: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "pmux-target-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["home", "config", "data", "run"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::fs::set_permissions(root.join("run"), std::fs::Permissions::from_mode(0o700)).unwrap();
        let host = root.join("host-stub");
        std::fs::write(&host, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&host, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self(root)
    }

    fn socket(&self) -> PathBuf {
        self.0.join("run").join("pmux.sock")
    }

    /// Where the updater keeps its installations.
    fn updates(&self) -> PathBuf {
        self.0.join("data").join("prismattyc").join("updates")
    }

    fn isolate(&self, command: &mut Command) {
        support::clear_command_env(command);
        command
            .env("PRISMATTYC_HOST", self.0.join("host-stub"))
            .env("HOME", self.0.join("home"))
            .env("XDG_CONFIG_HOME", self.0.join("config"))
            .env("XDG_DATA_HOME", self.0.join("data"))
            .env("XDG_RUNTIME_DIR", self.0.join("run"))
            .env("PRISMATTYC_CONFIG", self.0.join("config/prismattyc.toml"))
            .env("PRISMATTYC_NO_LOGIN_SERVICE", "1")
            .env_remove("PMUX_AGENT")
            .env_remove("PRISMATTYC_PANE_ID");
    }

    fn start(&self) -> Child {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pmuxd"));
        self.isolate(&mut command);
        let stderr = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.0.join("pmuxd.stderr"))
            .unwrap();
        let mut child = prismattyc_process::spawn(
            command
                .arg("--socket")
                .arg(self.socket())
                .args(["--", "/bin/sh", "-c", "exec sleep 999"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(stderr),
        )
        .expect("spawn pmuxd");
        let mut ready = String::new();
        std::io::BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut ready)
            .unwrap();
        assert_eq!(
            ready.trim_end(),
            self.socket().display().to_string(),
            "{}",
            self.log()
        );
        child
    }

    fn pmux_with(&self, args: &[&str], env: &[(&str, &Path)]) -> Output {
        let mut command = prismattyc_process::capture_command(env!("CARGO_BIN_EXE_pmux"));
        self.isolate(&mut command);
        for (key, value) in env {
            command.env(key, value);
        }
        command
            .arg("--socket")
            .arg(self.socket())
            .args(args)
            .stdin(Stdio::null());
        prismattyc_process::spawn(&mut command)
            .and_then(Child::wait_with_output)
            .expect("run pmux")
    }

    fn ok(&self, args: &[&str]) -> String {
        let output = self.pmux_with(args, &[]);
        assert!(
            output.status.success(),
            "pmux {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// The server started as `server` still runs and never handed its
    /// panes over.
    fn untouched(&self, server: &mut Child) {
        assert!(server.try_wait().unwrap().is_none(), "the server ended");
        assert!(
            !self.log().contains("took over the running panes"),
            "{}",
            self.log()
        );
        assert!(self.ok(&["ls"]).contains("work"));
    }

    fn stop(&self, mut server: Child) {
        self.ok(&["stop"]);
        server.wait().unwrap();
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.0.join("pmuxd.stderr")).unwrap_or_default()
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        if self.socket().exists() {
            let _ = self.pmux_with(&["stop"], &[]);
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn daemon(receipt: &str) -> serde_json::Value {
    let receipt: serde_json::Value = serde_json::from_str(
        receipt
            .lines()
            .rev()
            .find(|line| line.starts_with('{'))
            .unwrap_or("{}"),
    )
    .unwrap_or_else(|error| panic!("{error}: {receipt}"));
    receipt["components"]
        .as_array()
        .and_then(|components| {
            components
                .iter()
                .find(|component| component["component"] == "daemon")
        })
        .cloned()
        .unwrap_or_else(|| panic!("no daemon result: {receipt}"))
}

/// A server with one session, ready to be restarted.
fn serving(root: &Root) -> Child {
    let server = root.start();
    root.ok(&[
        "new",
        "--no-attach",
        "work",
        "/bin/sh",
        "-c",
        "exec sleep 999",
    ]);
    server
}

#[test]
fn a_build_tree_server_is_updated_with_limited_protection_and_says_so() {
    let root = Root::new("unmanaged");
    let server = serving(&root);
    let output = root.pmux_with(&["restart", "--daemon"], &[]);
    let receipt = String::from_utf8_lossy(&output.stdout);
    let daemon = daemon(&receipt);
    assert_eq!(daemon["status"], "updated_live", "{receipt}");
    assert_eq!(daemon["protection"], "limited", "{daemon}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("limited update protection"));
    assert!(
        root.log().contains("protection is limited"),
        "{}",
        root.log()
    );
    root.stop(server);
}

/// Install this build as the managed release, as the updater lays it out:
/// `pmux` and `pmuxd` that run this build, the other core binaries, and
/// their digests.
#[cfg(not(target_os = "macos"))]
fn install_this_build(root: &Root) -> PathBuf {
    use sha2::{Digest, Sha256};
    let target = prismattyc_mux::release_update::target().unwrap();
    let name = format!("v{VERSION}-{target}-1");
    let directory = root.updates().join(&name);
    std::fs::create_dir_all(&directory).unwrap();
    let mut digests = serde_json::Map::new();
    for binary in prismattyc_mux::release_update::BINARIES {
        let path = directory.join(binary);
        // The real programs run through small launchers, as the hand-over
        // only needs them to start; a launcher hashes in no time.
        let body = match binary {
            "pmux" => format!("#!/bin/sh\nexec '{}' \"$@\"\n", env!("CARGO_BIN_EXE_pmux")),
            "pmuxd" => format!("#!/bin/sh\nexec '{}' \"$@\"\n", env!("CARGO_BIN_EXE_pmuxd")),
            _ => format!("#!/bin/sh\necho {binary} {VERSION}\n"),
        };
        std::fs::write(&path, body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let digest = format!("sha256:{:x}", Sha256::digest(std::fs::read(&path).unwrap()));
        digests.insert(binary.into(), digest.into());
    }
    std::fs::write(
        directory.join("receipt.json"),
        serde_json::json!({
            "repository": prismattyc_mux::release_update::REPOSITORY,
            "version": VERSION,
            "target": target,
            "bin_dir": root.0.join("bin"),
            "digests": digests,
        })
        .to_string(),
    )
    .unwrap();
    std::os::unix::fs::symlink(&name, root.updates().join("current")).unwrap();
    directory
}

#[cfg(not(target_os = "macos"))]
#[test]
fn a_sound_installation_lets_the_update_run_with_a_way_back() {
    let root = Root::new("verified");
    install_this_build(&root);
    let server = serving(&root);
    let receipt = root.ok(&["restart", "--daemon"]);
    let daemon = daemon(&receipt);
    assert_eq!(daemon["status"], "updated_live", "{receipt}");
    assert_eq!(daemon["protection"], "rollback", "{daemon}");
    assert_eq!(daemon["rollback_to"], VERSION, "{daemon}");
    assert_eq!(daemon["rollback_check"], "digests", "{daemon}");
    assert!(
        root.log().contains(&format!(
            "it can go back to the installed {VERSION} (checked by digest)"
        )),
        "{}",
        root.log()
    );
    root.stop(server);
}

#[cfg(not(target_os = "macos"))]
#[test]
fn a_changed_or_missing_installation_defers_and_leaves_the_server_alone() {
    for (case, spoil) in [("changed", "prismattyc-host"), ("missing", "pmux-attach")] {
        let root = Root::new(case);
        let directory = install_this_build(&root);
        if case == "changed" {
            std::fs::write(directory.join(spoil), "#!/bin/sh\necho tampered\n").unwrap();
        } else {
            std::fs::remove_file(directory.join(spoil)).unwrap();
        }
        let mut server = serving(&root);
        let receipt = root.ok(&["restart", "--daemon"]);
        let daemon = daemon(&receipt);
        assert_eq!(daemon["status"], "deferred", "{case}: {receipt}");
        let detail = daemon["detail"].as_str().unwrap();
        assert!(
            detail.contains("the update did not start and the server was left running"),
            "{detail}"
        );
        assert!(detail.contains(spoil), "{case}: {detail}");
        // The same server still runs the session, and nothing was recorded.
        root.untouched(&mut server);
        assert_eq!(update_record::load(&root.socket()), Loaded::Missing);
        root.stop(server);
    }
}

#[cfg(target_os = "macos")]
#[test]
fn an_app_that_fails_its_signature_check_defers_and_leaves_the_server_alone() {
    // The kept app for the running version is not a signed release.
    let root = Root::new("unsigned-app");
    let kept = root.0.join("Previous.app");
    std::fs::create_dir_all(kept.join("Contents/MacOS")).unwrap();
    std::fs::create_dir_all(root.updates()).unwrap();
    std::fs::write(
        root.updates().join("macos-app.json"),
        serde_json::json!({
            "repository": prismattyc_mux::release_update::REPOSITORY,
            "version": "999.0.0",
            "target": "universal-apple-darwin",
            "app": root.0.join("Prismattyc.app"),
            "previous_app": kept,
            "previous_version": VERSION,
        })
        .to_string(),
    )
    .unwrap();
    let mut server = serving(&root);
    let receipt = root.ok(&["restart", "--daemon"]);
    let daemon = daemon(&receipt);
    assert_eq!(daemon["status"], "deferred", "{receipt}");
    assert!(
        daemon["detail"]
            .as_str()
            .unwrap()
            .contains(&format!("the {VERSION} app to go back to failed its check")),
        "{daemon}"
    );
    root.untouched(&mut server);
    assert_eq!(update_record::load(&root.socket()), Loaded::Missing);
    root.stop(server);
}

#[test]
fn no_install_replaces_the_way_back_while_an_update_is_on_trial() {
    let root = Root::new("on-trial");
    let socket = root.socket();
    let on_trial = |deadline_ms| Record {
        phase: Phase::Trial,
        trial_deadline_ms: Some(deadline_ms),
        ..Record::new("0.3.89", "0.3.90", None)
    };
    // The update cannot be fetched either, so a refusal must come first.
    let offline = root.0.join("offline");
    std::fs::create_dir_all(&offline).unwrap();
    std::fs::write(offline.join("curl"), "#!/bin/sh\nexit 7\n").unwrap();
    std::fs::set_permissions(offline.join("curl"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = PathBuf::from(format!(
        "{}:{}",
        offline.display(),
        std::env::var("PATH").unwrap_or_default()
    ));
    let update = |args: &[&str]| {
        let output = root.pmux_with(args, &[("PATH", &path), ("PMUX_SOCKET", &socket)]);
        assert!(!output.status.success());
        String::from_utf8_lossy(&output.stderr).into_owned()
    };

    update_record::write(&socket, &on_trial(update_record::now_ms() + 600_000)).unwrap();
    for args in [&["update", "--json"][..], &["update", "--rollback"]] {
        let said = update(args);
        assert!(
            said.contains("an update from 0.3.89 to 0.3.90 is still on trial"),
            "{args:?}: {said}"
        );
        assert!(said.contains("Nothing was installed"), "{said}");
    }
    // Checking for a release replaces nothing, so it still runs.
    assert!(!update(&["update", "--check", "--json"]).contains("still on trial"));

    // A trial past its deadline is for the next start to decide; it does
    // not hold installs back.
    update_record::write(&socket, &on_trial(update_record::now_ms() - 1)).unwrap();
    assert!(!update(&["update", "--json"]).contains("still on trial"));
}
