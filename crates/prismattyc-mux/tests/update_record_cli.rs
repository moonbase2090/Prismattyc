//! The pending-update record through the real server and CLI: a live
//! hand-over records its trial and leaves nothing behind, and a server start
//! acts on a trial that was cut off. A hand-over also keeps each running
//! program's screen exactly as it was.
#![cfg(unix)]

mod support;

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

#[cfg(not(target_os = "macos"))]
use prismattyc_mux::release_update::Check;
use prismattyc_mux::release_update::RollbackTarget;
use prismattyc_mux::update_record::{self, Loaded, Phase, Record};

/// A private server's directory. The flag turns on its pane-log checkpoints,
/// as an installed server has them.
struct Root(PathBuf, bool);

impl Root {
    fn new(tag: &str) -> Self {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "pmux-record-{tag}-{}-{}",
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
        Self(root, false)
    }

    /// [`Root::new`] for a server that keeps pane-log checkpoints.
    fn with_pane_log(tag: &str) -> Self {
        let mut root = Self::new(tag);
        root.1 = true;
        root
    }

    fn socket(&self) -> PathBuf {
        self.0.join("run").join("pmux.sock")
    }

    fn stderr(&self) -> PathBuf {
        self.0.join("pmuxd.stderr")
    }

    fn isolate(&self, command: &mut Command) {
        support::clear_command_env(command);
        command
            .env("PRISMATTYC_HOST", self.0.join("host-stub"))
            .env("HOME", self.0.join("home"))
            .env("XDG_CONFIG_HOME", self.0.join("config"))
            .env("XDG_DATA_HOME", self.0.join("data"))
            .env("PRISMATTYC_CONFIG", self.0.join("config/prismattyc.toml"))
            .env("PRISMATTYC_NO_LOGIN_SERVICE", "1")
            .env_remove("PMUX_AGENT")
            .env_remove("PRISMATTYC_PANE_ID");
        if self.1 {
            command.env("PMUX_PANE_LOG", self.0.join("pane-log.json"));
        }
    }

    /// Start pmuxd on the socket and wait until it says it is ready. Its
    /// stderr is appended to one file across starts.
    fn start(&self) -> Child {
        self.start_with(&[])
    }

    /// [`Root::start`] with extra server arguments.
    fn start_with(&self, args: &[&str]) -> Child {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pmuxd"));
        self.isolate(&mut command);
        let stderr = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.stderr())
            .unwrap();
        let mut child = prismattyc_process::spawn(
            command
                .arg("--socket")
                .arg(self.socket())
                .args(args)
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
            "pmuxd did not start: {}",
            self.log()
        );
        child
    }

    /// Start pmuxd as the new release on trial, and have it killed as it
    /// starts, as when the machine stops again during the retry.
    fn start_cut_off(&self) {
        use std::os::unix::process::ExitStatusExt;
        let mut command = Command::new(env!("CARGO_BIN_EXE_pmuxd"));
        self.isolate(&mut command);
        let stderr = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.stderr())
            .unwrap();
        let status = prismattyc_process::spawn(
            command
                .env(prismattyc_mux::update_fault::VAR, "kill-at-start")
                .arg("--socket")
                .arg(self.socket())
                .args(["--", "/bin/sh", "-c", "exec sleep 999"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(stderr),
        )
        .and_then(|mut child| child.wait())
        .expect("run pmuxd");
        assert_eq!(status.signal(), Some(libc::SIGKILL), "{}", self.log());
    }

    fn pmux(&self, args: &[&str]) -> Output {
        let mut command = prismattyc_process::capture_command(env!("CARGO_BIN_EXE_pmux"));
        self.isolate(&mut command);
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
        let output = self.pmux(args);
        assert!(
            output.status.success(),
            "pmux {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn stop(&self, mut server: Child) {
        self.ok(&["stop"]);
        server.wait().unwrap();
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.stderr()).unwrap_or_default()
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        if self.socket().exists() {
            let _ = self.pmux(&["stop"]);
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn record(socket: &Path) -> Record {
    match update_record::load(socket) {
        Loaded::Record(record) => record,
        other => panic!("no update record: {other:?}"),
    }
}

#[test]
fn a_live_hand_over_runs_as_a_recorded_trial_and_leaves_no_record() {
    let root = Root::new("hand-over");
    let server = root.start();
    root.ok(&[
        "new",
        "--no-attach",
        "work",
        "/bin/sh",
        "-c",
        "exec sleep 999",
    ]);
    let receipt = root.ok(&["restart", "--daemon"]);
    assert!(receipt.contains("\"updated_live\""), "{receipt}");
    // The new server found the record in trial when it took the panes over:
    // it was written before the old server was asked to hand over.
    let log = root.log();
    assert!(
        log.contains("pending update: this server is the new release in trial"),
        "{log}"
    );
    // Committed, reported, and then gone.
    assert_eq!(update_record::load(&root.socket()), Loaded::Missing);
    root.stop(server);
}

/// Wait until the session's screen shows `text`. A watching attach prints a
/// line for each screen revision, so this waits on the server, not on time.
fn await_screen(root: &Root, session: &str, text: &str) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_pmux"));
    root.isolate(&mut command);
    let mut watch = prismattyc_process::spawn(
        command
            .arg("--socket")
            .arg(root.socket())
            .args(["attach", session, "--watch", "--json"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null()),
    )
    .expect("spawn a watching attach");
    let found = std::io::BufReader::new(watch.stdout.take().unwrap())
        .lines()
        .map_while(Result::ok)
        .any(|line| line.contains(text));
    let _ = watch.kill();
    let _ = watch.wait();
    assert!(found, "{text:?} never showed in {session}");
}

/// A pane's program keeps running through a live hand-over, so its screen
/// must come through unchanged: a full screen keeps its cursor on the prompt
/// line, where the next input appears, and its history gains nothing. The
/// pane-log checkpoint, written just before the hand-over, is for programs
/// that are started again and must not be laid over a running one.
#[test]
fn a_live_hand_over_keeps_a_full_screen_and_its_cursor() {
    let root = Root::with_pane_log("full-screen");
    let server = root.start();
    // Thirty lines fill the 24-row screen, so the prompt is on the bottom
    // row; cat then leaves the cursor after it, and the terminal echoes
    // typed text there.
    root.ok(&[
        "new",
        "--no-attach",
        "work",
        "/bin/sh",
        "-c",
        "i=0; while [ $i -lt 30 ]; do echo line-$i; i=$((i+1)); done; printf 'ready$ '; exec cat",
    ]);
    await_screen(&root, "work", "ready$");
    let history = root.ok(&["save-buffer", "work", "-", "--history"]);
    assert!(
        history.contains("line-0 "),
        "the screen did not scroll: {history}"
    );

    let receipt = root.ok(&["restart", "--daemon"]);
    assert!(receipt.contains("\"updated_live\""), "{receipt}");
    assert_eq!(
        root.ok(&["save-buffer", "work", "-", "--history"]),
        history,
        "the hand-over changed the pane's history"
    );
    root.ok(&["send", "work", "typed"]);
    await_screen(&root, "work", "typed");
    let screen = root.ok(&["save-buffer", "work", "-"]);
    let last = screen.lines().rev().find(|line| !line.trim().is_empty());
    assert_eq!(
        last.map(str::trim_end),
        Some("ready$ typed"),
        "typed text must follow the prompt: {screen}"
    );
    root.stop(server);
}

#[test]
fn a_retried_trial_commits_once_the_server_is_healthy() {
    // The machine stopped during a trial: no server is left, and the record
    // says the new release (this build) was on trial. It names the trial's
    // standby, whose pid another process may have now: here a live `sleep`,
    // which a SIGUSR1 would end.
    let root = Root::new("cut-off");
    let socket = root.socket();
    let mut other = prismattyc_process::spawn(
        Command::new("/bin/sleep")
            .arg("999")
            .stdout(Stdio::null())
            .stderr(Stdio::null()),
    )
    .expect("spawn sleep");
    let cut_off = Record {
        phase: Phase::Trial,
        trial_deadline_ms: Some(update_record::now_ms()),
        standby_pid: Some(other.id()),
        ..Record::new("0.0.1", env!("CARGO_PKG_VERSION"), None)
    };
    update_record::write(&socket, &cut_off).unwrap();

    // The first start is the one retry, counted before it goes on, and
    // commits once it is healthy, so no later start rolls it back.
    let server = root.start();
    let committed_line = format!("the update to {} is committed", env!("CARGO_PKG_VERSION"));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    // The server writes the record, then says so: wait for both before it
    // is stopped. Each look also asks the server for its sessions; no fixed
    // wait.
    while record(&socket).phase != Phase::Committed || !root.log().contains(&committed_line) {
        assert!(
            std::time::Instant::now() < deadline,
            "the retry did not commit: {:?}\n{}",
            record(&socket),
            root.log()
        );
        root.ok(&["ls"]);
    }
    let committed = record(&socket);
    assert_eq!(committed.attempts, 1);
    assert_eq!(committed.standby_pid, None);
    assert!(
        other.try_wait().unwrap().is_none(),
        "the dead trial's standby pid was signalled"
    );
    root.stop(server);
    let log = root.log();
    assert!(
        log.contains("pending update: an update's trial was cut off; this start is its one retry"),
        "{log}"
    );
    let _ = other.kill();
    let _ = other.wait();
}

#[test]
fn a_start_drops_the_record_of_an_update_that_never_touched_the_server() {
    // Installed, then stopped before the hand-over: nothing to undo.
    let root = Root::new("installed");
    let socket = root.socket();
    update_record::write(
        &socket,
        &Record::new("0.0.1", env!("CARGO_PKG_VERSION"), None),
    )
    .unwrap();
    let server = root.start();
    assert_eq!(update_record::load(&socket), Loaded::Missing);
    root.stop(server);
    assert!(
        root.log()
            .contains("an update stopped before the server was touched; its record was dropped"),
        "{}",
        root.log()
    );
}

#[test]
fn a_failed_install_leaves_the_server_running_and_no_record() {
    use std::os::unix::fs::PermissionsExt;
    let root = Root::new("failed-install");
    let server = root.start();
    root.ok(&[
        "new",
        "--no-attach",
        "work",
        "/bin/sh",
        "-c",
        "exec sleep 999",
    ]);
    // The release cannot be fetched: the update fails before installing.
    let offline = root.0.join("offline");
    std::fs::create_dir_all(&offline).unwrap();
    let curl = offline.join("curl");
    std::fs::write(&curl, "#!/bin/sh\nexit 7\n").unwrap();
    std::fs::set_permissions(&curl, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        offline.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut command = prismattyc_process::capture_command(env!("CARGO_BIN_EXE_pmux"));
    root.isolate(&mut command);
    command
        .env("PATH", path)
        .arg("--socket")
        .arg(root.socket())
        .arg("update")
        .stdin(Stdio::null());
    let update = prismattyc_process::spawn(&mut command)
        .and_then(Child::wait_with_output)
        .expect("run pmux update");
    let said = String::from_utf8_lossy(&update.stderr);
    assert!(!update.status.success(), "{said}");
    assert!(said.contains("Nothing was installed"), "{said}");
    assert_eq!(update_record::load(&root.socket()), Loaded::Missing);
    // The same server still runs the session.
    assert!(root.ok(&["ls"]).contains("work"));
    root.stop(server);
}

/// The one saved workspace file under the isolated data directory.
fn saved_workspace(root: &Root) -> PathBuf {
    fn find(dir: &Path, found: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                find(&path, found);
            } else if path
                .file_name()
                .is_some_and(|name| name == "workspace.json")
            {
                found.push(path);
            }
        }
    }
    let mut found = Vec::new();
    find(&root.0.join("data"), &mut found);
    assert_eq!(found.len(), 1, "{found:?}");
    found.remove(0)
}

/// Run a server with one session named `name`, then stop it saving the
/// workspace.
fn save_session(root: &Root, name: &str) {
    let mut server = root.start();
    root.ok(&[
        "new",
        "--no-attach",
        name,
        "/bin/sh",
        "-c",
        "exec sleep 999",
    ]);
    root.ok(&["stop", "--save"]);
    server.wait().unwrap();
}

#[test]
fn a_retried_trial_restores_the_workspace_saved_before_the_hand_over() {
    let root = Root::new("frozen");
    let socket = root.socket();
    // The workspace the updater froze before the hand-over.
    save_session(&root, "frozen");
    let frozen = root.0.join("update-workspace.json");
    std::fs::copy(saved_workspace(&root), &frozen).unwrap();
    // A later checkpoint with other sessions, which an ordinary restore
    // would use.
    save_session(&root, "later");
    assert!(std::fs::read_to_string(saved_workspace(&root))
        .unwrap()
        .contains("\"later\""));
    // The trial was cut off with no server left.
    let cut_off = Record {
        phase: Phase::Trial,
        trial_deadline_ms: Some(update_record::now_ms()),
        ..Record::new("0.0.1", env!("CARGO_PKG_VERSION"), Some(frozen))
    };
    update_record::write(&socket, &cut_off).unwrap();

    // Started as a restoring server would be: the retry restores the frozen
    // workspace, not the later checkpoint.
    let server = root.start_with(&["--restore-workspace"]);
    let sessions = root.ok(&["ls"]);
    assert!(sessions.contains("frozen"), "{sessions}\n{}", root.log());
    assert!(!sessions.contains("later"), "{sessions}");
    assert_eq!(record(&socket).attempts, 1);
    root.stop(server);
    assert!(
        root.log().contains("sessions saved before the update"),
        "{}",
        root.log()
    );
}

/// A server that is busy, as one writing a live-update record is: it holds
/// its lock and its listener queues connections, but nothing answers.
struct Paused(libc::pid_t);

impl Paused {
    fn pause(server: &Child) -> Self {
        let pid = server.id() as libc::pid_t;
        // SAFETY: stops this test's own child; `Drop` continues it.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGSTOP) }, 0);
        Self(pid)
    }
}

impl Drop for Paused {
    fn drop(&mut self) {
        // SAFETY: continues this test's own child.
        unsafe { libc::kill(self.0, libc::SIGCONT) };
    }
}

/// `pmux restart --daemon --plan`, with its stderr read line by line.
fn planned_restart(root: &Root, env: &[(&str, &str)]) -> Child {
    let mut command = Command::new(env!("CARGO_BIN_EXE_pmux"));
    root.isolate(&mut command);
    for (key, value) in env {
        command.env(key, value);
    }
    prismattyc_process::spawn(
        command
            .arg("--socket")
            .arg(root.socket())
            .args(["restart", "--daemon", "--plan"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    )
    .expect("run pmux restart")
}

#[test]
fn a_restart_waits_for_a_busy_server_past_one_read_and_then_reads_its_sessions() {
    let root = Root::new("busy-read");
    let server = root.start();
    let paused = Paused::pause(&server);
    let mut restart = planned_restart(&root, &[]);
    // The restart says it is waiting once the server has been silent for
    // 5 s, longer than a read's own timeout and as long as a restart used to
    // wait in all. Continue the server only then, so the sessions can come
    // only from a read after that.
    let mut stderr = std::io::BufReader::new(restart.stderr.take().unwrap());
    let mut said = String::new();
    loop {
        let mut line = String::new();
        let read = stderr.read_line(&mut line).unwrap();
        said.push_str(&line);
        if read == 0 || line.contains("busy; waiting") {
            break;
        }
    }
    assert!(said.contains("busy; waiting"), "{said}");
    drop(paused);
    let output = restart.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{said}{stdout}");
    let plan: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(plan["status"], "planned", "{plan}");
    assert_eq!(plan["sessions"].as_array().map(Vec::len), Some(1), "{plan}");
    root.stop(server);
}

#[test]
fn a_server_busy_with_a_live_update_is_reported_as_one() {
    let root = Root::new("busy-update");
    let server = root.start();
    let mut trial = Record::new("1.0.0", "1.0.1", None);
    trial.phase = Phase::Trial;
    update_record::write(&root.socket(), &trial).unwrap();
    let paused = Paused::pause(&server);
    let restart = planned_restart(&root, &[("PMUX_SESSION_READ_WAIT_MS", "1")]);
    let output = restart.wait_with_output().unwrap();
    drop(paused);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("A live update of the pmux server from 1.0.0 to 1.0.1 is under way"),
        "{stderr}"
    );
    assert!(!stderr.contains("No sessions were stopped"), "{stderr}");
    update_record::remove(&root.socket()).unwrap();
    root.stop(server);
}

/// A trial cut off with no server left, whose new release (this build) is
/// killed again as its one retry starts, with the workspace frozen before
/// the hand-over and a later checkpoint that has other sessions.
fn cut_off_twice(root: &Root, from: &str, rollback: Option<RollbackTarget>) {
    save_session(root, "frozen");
    let frozen = root.0.join("update-workspace.json");
    std::fs::copy(saved_workspace(root), &frozen).unwrap();
    save_session(root, "later");
    let cut_off = Record {
        phase: Phase::Trial,
        trial_deadline_ms: Some(update_record::now_ms()),
        rollback,
        ..Record::new(from, env!("CARGO_PKG_VERSION"), Some(frozen))
    };
    update_record::write(&root.socket(), &cut_off).unwrap();
    root.start_cut_off();
    let retried = record(&root.socket());
    assert_eq!((retried.phase, retried.attempts), (Phase::Trial, 1));
}

#[test]
fn a_start_cut_off_twice_with_nothing_to_go_back_to_runs_once_more_and_ends_the_update() {
    let root = Root::new("nothing-kept");
    let socket = root.socket();
    cut_off_twice(&root, "0.0.1", None);

    // The next start has no release to go back to: it starts once more from
    // the frozen workspace and ends the update with the reason.
    let server = root.start();
    let sessions = root.ok(&["ls"]);
    assert!(sessions.contains("frozen"), "{sessions}\n{}", root.log());
    assert!(!sessions.contains("later"), "{sessions}");
    let ended = record(&socket);
    assert_eq!(ended.phase, Phase::Committed);
    let reason = ended.reason.unwrap_or_default();
    assert!(
        reason.contains("could not be rolled back: this pmux was not installed by pmux update"),
        "{reason}"
    );
    root.stop(server);
    let log = root.log();
    assert!(
        log.contains(&format!("pmuxd: pending update: {reason}")),
        "{log}"
    );

    // Never retried or rolled back again.
    let server = root.start();
    root.stop(server);
    let log = root.log();
    assert_eq!(
        log.matches("this start is its one retry").count(),
        1,
        "{log}"
    );
    assert_eq!(log.matches("the update is rolled back").count(), 1, "{log}");
}

/// Install this build as the managed release, as the updater lays it out:
/// launchers for `pmux` and `pmuxd`, the other core binaries, and digests.
/// Returns the installation to go back to.
#[cfg(not(target_os = "macos"))]
fn install_this_build(root: &Root) -> RollbackTarget {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;
    let version = env!("CARGO_PKG_VERSION");
    let target = prismattyc_mux::release_update::target().unwrap();
    let name = format!("v{version}-{target}-1");
    let updates = root.0.join("data").join("prismattyc").join("updates");
    let directory = updates.join(&name);
    std::fs::create_dir_all(&directory).unwrap();
    let mut digests = serde_json::Map::new();
    for binary in prismattyc_mux::release_update::BINARIES {
        let path = directory.join(binary);
        let body = match binary {
            "pmux" => format!("#!/bin/sh\nexec '{}' \"$@\"\n", env!("CARGO_BIN_EXE_pmux")),
            "pmuxd" => format!("#!/bin/sh\nexec '{}' \"$@\"\n", env!("CARGO_BIN_EXE_pmuxd")),
            _ => format!("#!/bin/sh\necho {binary} {version}\n"),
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
            "version": version,
            "target": target,
            "bin_dir": root.0.join("bin"),
            "digests": digests,
        })
        .to_string(),
    )
    .unwrap();
    std::os::unix::fs::symlink(&name, updates.join("current")).unwrap();
    RollbackTarget {
        version: version.into(),
        location: std::fs::canonicalize(&directory).unwrap(),
        check: Check::Digests,
    }
}

#[cfg(not(target_os = "macos"))]
#[test]
fn a_start_cut_off_twice_goes_back_to_the_kept_release_with_the_frozen_workspace() {
    let root = Root::new("kept");
    let socket = root.socket();
    let kept = install_this_build(&root);
    let pmuxd = kept.location.join("pmuxd");
    cut_off_twice(&root, env!("CARGO_PKG_VERSION"), Some(kept));

    // The next start checks the kept release again and starts it in its
    // place, without being asked to restore: the kept release restores the
    // frozen workspace, not the later checkpoint.
    let server = root.start();
    let sessions = root.ok(&["ls"]);
    assert!(sessions.contains("frozen"), "{sessions}\n{}", root.log());
    assert!(!sessions.contains("later"), "{sessions}");
    let rolled_back = record(&socket);
    assert_eq!(rolled_back.phase, Phase::RolledBack);
    let reason = rolled_back.reason.unwrap_or_default();
    assert!(
        reason.contains("stopped twice before it was found healthy"),
        "{reason}"
    );
    root.stop(server);
    let log = root.log();
    assert!(
        log.contains(&format!(
            "going back to the previous release: starting {}",
            pmuxd.display()
        )),
        "{log}"
    );
    // The kept release restored it, not this one before it was replaced.
    assert!(!log.contains("sessions saved before the update"), "{log}");
    assert!(
        log.contains("an update just finished; its record is kept for the restart to report"),
        "{log}"
    );
    // The later checkpoint was set aside, not lost.
    let set_aside = std::fs::read_dir(saved_workspace(&root).parent().unwrap())
        .unwrap()
        .flatten()
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("workspace-set-aside-")
        })
        .expect("the later checkpoint was set aside");
    assert!(std::fs::read_to_string(set_aside.path())
        .unwrap()
        .contains("\"later\""));
}

/// A command sent to a busy server, as one taking many panes back after an
/// update is, waits for it and says so, instead of failing when its first
/// read times out.
#[test]
fn a_command_waits_for_a_busy_server_instead_of_failing() {
    let root = Root::new("busy-command");
    let server = root.start();
    root.ok(&[
        "new",
        "--no-attach",
        "work",
        "/bin/sh",
        "-c",
        "exec sleep 999",
    ]);
    let paused = Paused::pause(&server);
    let mut command = prismattyc_process::capture_command(env!("CARGO_BIN_EXE_pmux"));
    root.isolate(&mut command);
    command
        .arg("--socket")
        .arg(root.socket())
        .arg("ls")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut ls = prismattyc_process::spawn(&mut command).expect("run pmux ls");
    // The server is resumed only once the command has said it waits, so a
    // command that gives up on its first timed-out read fails here.
    let mut said = Vec::new();
    let mut stderr = std::io::BufReader::new(ls.stderr.take().unwrap());
    loop {
        let mut line = String::new();
        if stderr.read_line(&mut line).unwrap() == 0 {
            panic!("pmux ls ended without waiting for the busy server: {said:?}");
        }
        let waiting = line.contains("the pmux server is busy; waiting for it to answer");
        said.push(line);
        if waiting {
            break;
        }
    }
    drop(paused);
    let output = ls.wait_with_output().unwrap();
    let listing = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{said:?}\n{listing}");
    assert!(listing.contains("session work "), "{listing}");
    root.stop(server);
}
