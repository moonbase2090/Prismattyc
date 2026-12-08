//! The live update's standby through the real server and CLI: a new server
//! that fails its trial is rolled back by the standby, and the previous
//! release serves the same panes with the same programs. A healthy new
//! server commits, and the standby stands down.
//!
//! Faults are injected with the debug-only `PMUX_TEST_UPDATE_FAULT`, set on
//! the server before the update. They act only while the update is in
//! trial, so the server before it and the previous release after a rollback
//! run normally.
#![cfg(unix)]

mod support;

use std::io::{BufRead, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc::Receiver;
use std::sync::{PoisonError, RwLock, RwLockReadGuard};
use std::time::Duration;

use prismattyc_mux::update_record::{self, Loaded};

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// A short trial deadline, so a hung trial is decided quickly.
const SHORT_TRIAL_MS: &str = "3000";

/// The many-pane tests load the machine enough to starve a test that gives
/// its program a few seconds to start, so each of them runs alone: it holds
/// this for writing, and every other test holds it for reading while its
/// [`Root`] lives.
static MACHINE: RwLock<()> = RwLock::new(());

struct Root(
    PathBuf,
    #[expect(dead_code, reason = "held, not read: it keeps MACHINE shared")]
    Option<RwLockReadGuard<'static, ()>>,
);

impl Root {
    fn new(tag: &str) -> Self {
        let shared = MACHINE.read().unwrap_or_else(PoisonError::into_inner);
        Self::create(tag, Some(shared))
    }

    /// A root for a test that already holds [`MACHINE`] for writing.
    fn alone(tag: &str) -> Self {
        Self::create(tag, None)
    }

    fn create(tag: &str, shared: Option<RwLockReadGuard<'static, ()>>) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        // Short: the socket path under it must fit a Unix socket address,
        // which on macOS is 104 bytes with a long temporary directory.
        let short_tag: String = tag.chars().take(10).collect();
        let root = std::env::temp_dir().join(format!(
            "psb-{short_tag}-{}-{}",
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
        Self(root, shared)
    }

    fn socket(&self) -> PathBuf {
        self.0.join("run").join("pmux.sock")
    }

    #[cfg(not(target_os = "macos"))]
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

    /// The command that starts pmuxd on this root, with `faults` for its
    /// update's trial.
    fn server_command(&self, faults: Option<&str>) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pmuxd"));
        self.isolate(&mut command);
        if let Some(faults) = faults {
            command.env(prismattyc_mux::update_fault::VAR, faults);
        }
        command
            .arg("--socket")
            .arg(self.socket())
            .args(["--", "/bin/sh", "-c", "exec sleep 999"])
            .stdin(Stdio::null());
        command
    }

    /// Start pmuxd with `faults` for its update's trial, and wait until it
    /// says it is ready.
    fn start(&self, faults: Option<&str>) -> Child {
        let stderr = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.0.join("pmuxd.stderr"))
            .unwrap();
        let child = prismattyc_process::spawn(
            self.server_command(faults)
                .stdout(Stdio::piped())
                .stderr(stderr),
        )
        .expect("spawn pmuxd");
        self.ready(child)
    }

    /// [`Root::start`], with each line the server and the processes that
    /// share its log (the standby, a rolled-back server) write.
    fn start_logged(&self, faults: Option<&str>) -> (Child, Receiver<String>) {
        let mut child = prismattyc_process::spawn(
            self.server_command(faults)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
        )
        .expect("spawn pmuxd");
        let lines = forward_lines(child.stderr.take().unwrap(), self.0.join("pmuxd.stderr"));
        (self.ready(child), lines)
    }

    /// Start pmuxd again on this root, as the login service does when the
    /// server it started ends, with each line it writes.
    fn start_again(&self) -> (Child, Receiver<String>) {
        let mut child = prismattyc_process::spawn(
            self.server_command(None)
                .stdout(Stdio::null())
                .stderr(Stdio::piped()),
        )
        .expect("spawn pmuxd again");
        let lines = forward_lines(child.stderr.take().unwrap(), self.0.join("again.stderr"));
        (child, lines)
    }

    /// Wait until `child`, a pmuxd started on this root, says it is ready.
    fn ready(&self, mut child: Child) -> Child {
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

    fn pmux_with(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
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
            "pmux {args:?}: {}\n{}",
            String::from_utf8_lossy(&output.stderr),
            self.log()
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// Restart the server as an update does, with a short trial deadline.
    /// Returns the daemon's result and the restart's stderr.
    fn restart(&self) -> (serde_json::Value, String) {
        self.restart_with_deadline(SHORT_TRIAL_MS)
    }

    /// [`Root::restart`] with a trial deadline of `ms`.
    fn restart_with_deadline(&self, ms: &str) -> (serde_json::Value, String) {
        let output = self.pmux_with(
            &["restart", "--daemon"],
            &[("PMUX_TEST_TRIAL_DEADLINE_MS", ms)],
        );
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        (daemon(&stdout, &stderr), stderr)
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.0.join("pmuxd.stderr")).unwrap_or_default()
    }

    /// The process id of the program in `session`'s pane, from `pmux ls`.
    fn program_pid(&self, session: &str) -> u32 {
        let listing = self.ok(&["ls"]);
        let mut lines = listing
            .lines()
            .skip_while(|line| !line.starts_with(&format!("session {session} ")));
        lines
            .find_map(|line| {
                let (_, after) = line.split_once("(pid ")?;
                after.split(')').next()?.parse().ok()
            })
            .unwrap_or_else(|| panic!("no program pid for {session}:\n{listing}"))
    }

    /// `session`'s screen and scrollback.
    fn screen(&self, session: &str) -> String {
        self.ok(&["save-buffer", session, "-", "--history"])
    }

    /// Start `session` running a program that prints `marker`, says it did
    /// through a FIFO, and then echoes each line it reads to a second FIFO
    /// (see [`Root::takes_input`]). Returns once the marker is printed.
    fn session_with_marker(&self, session: &str, marker: &str) {
        let fifo = self.0.join(format!("{session}.ready"));
        let path = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: mkfifo reads the path only.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        let (sent, ready) = std::sync::mpsc::channel();
        let reader = fifo.clone();
        std::thread::spawn(move || {
            let mut line = String::new();
            if let Ok(file) = std::fs::File::open(&reader) {
                let _ = std::io::BufReader::new(file).read_line(&mut line);
            }
            let _ = sent.send(line);
        });
        let input = self.0.join(format!("{session}.input"));
        let input_path = std::ffi::CString::new(input.to_str().unwrap()).unwrap();
        // SAFETY: mkfifo reads the path only.
        assert_eq!(unsafe { libc::mkfifo(input_path.as_ptr(), 0o600) }, 0);
        let script = format!(
            "printf '%s\\n' {marker}; printf 'ready\\n' > '{}'; \
             while read -r line; do printf 'got %s\\n' \"$line\" > '{}'; done",
            fifo.display(),
            input.display()
        );
        self.ok(&["new", "--no-attach", session, "/bin/sh", "-c", &script]);
        let line = ready
            .recv_timeout(Duration::from_secs(10))
            .unwrap_or_else(|_| panic!("{session} never printed its marker"));
        assert_eq!(line.trim(), "ready");
    }
}

impl Root {
    /// Type `text` into `session` and wait for its program to read it.
    fn takes_input(&self, session: &str, text: &str) {
        let input = self.0.join(format!("{session}.input"));
        let (sent, got) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            if let Ok(file) = std::fs::File::open(&input) {
                let _ = std::io::BufReader::new(file).read_line(&mut line);
            }
            let _ = sent.send(line);
        });
        let listing = self.ok(&["ls"]);
        let pane = listing
            .lines()
            .skip_while(|line| !line.starts_with(&format!("session {session} ")))
            .find_map(|line| line.trim_start().strip_prefix("pane ")?.split(' ').next())
            .unwrap_or_else(|| panic!("no pane for {session}:\n{listing}"))
            .to_owned();
        self.ok(&["send", &pane, text, "--enter", "--force"]);
        let line = got
            .recv_timeout(Duration::from_secs(10))
            .unwrap_or_else(|_| panic!("{session} never read its input\n{}", self.log()));
        assert_eq!(line.trim(), format!("got {text}"));
    }
}

impl Root {
    /// Wait for this update's standby to exit, as it does once the update
    /// committed: it must not outlive the trial.
    fn standby_stands_down(&self) {
        let log = self.log();
        let pid: libc::pid_t = log
            .split("started the update standby (pid ")
            .nth(1)
            .and_then(|rest| rest.split(')').next())
            .and_then(|pid| pid.parse().ok())
            .unwrap_or_else(|| panic!("no standby pid in the log:\n{log}"));
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        // Each look also asks the server for its sessions; no fixed wait.
        // SAFETY: signal 0 only checks that the process exists.
        while unsafe { libc::kill(pid, 0) } == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "the standby (pid {pid}) did not stand down:\n{}",
                self.log()
            );
            self.ok(&["ls"]);
        }
        assert!(!self.log().contains("rolling back"), "{}", self.log());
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

/// Copy each line `from` writes to the file `log`, and send it on.
fn forward_lines(from: std::process::ChildStderr, log: PathBuf) -> Receiver<String> {
    let (sent, lines) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
            .unwrap();
        for line in std::io::BufReader::new(from).lines().map_while(Result::ok) {
            let _ = writeln!(file, "{line}");
            let _ = sent.send(line);
        }
    });
    lines
}

/// Wait for a line in `lines` that contains `text`, and return it. Fails
/// with every line seen when the writers end or 10 s pass first.
fn said(lines: &Receiver<String>, text: &str) -> String {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut seen = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match lines.recv_timeout(left) {
            Ok(line) if line.contains(text) => return line,
            Ok(line) => seen.push(line),
            Err(why) => panic!("never said {text:?} ({why}):\n{}", seen.join("\n")),
        }
    }
}

fn daemon(stdout: &str, stderr: &str) -> serde_json::Value {
    let receipt: serde_json::Value = serde_json::from_str(
        stdout
            .lines()
            .rev()
            .find(|line| line.starts_with('{'))
            .unwrap_or("{}"),
    )
    .unwrap_or_else(|error| panic!("{error}: {stdout}\n{stderr}"));
    receipt["components"]
        .as_array()
        .and_then(|components| {
            components
                .iter()
                .find(|component| component["component"] == "daemon")
        })
        .cloned()
        .unwrap_or_else(|| panic!("no daemon result: {stdout}\n{stderr}"))
}

/// A server with two sessions, `work` with a marker on its screen and
/// `second`, started with `faults` for its update's trial.
struct Serving {
    server: Child,
    work_pid: u32,
    second_pid: u32,
}

fn serving(root: &Root, faults: Option<&str>) -> Serving {
    let server = root.start(faults);
    root.session_with_marker("work", "MARK-BEFORE-UPDATE");
    root.session_with_marker("second", "SECOND-SESSION");
    Serving {
        server,
        work_pid: root.program_pid("work"),
        second_pid: root.program_pid("second"),
    }
}

/// After a failed trial: the restart reported a rollback with `reason`,
/// never stopped or restored anything, and the previous release serves the
/// same programs with the marker still on screen.
fn rolled_back_with_the_panes_kept(root: &Root, before: Serving, reason: &str) {
    let Serving {
        mut server,
        work_pid,
        second_pid,
    } = before;
    let (result, stderr) = root.restart();
    assert_eq!(result["status"], "rolled_back", "{result}\n{}", root.log());
    let detail = result["detail"].as_str().unwrap_or_default();
    assert!(detail.contains(reason), "{detail}\n{}", root.log());
    assert!(
        detail.contains(&format!("Your sessions kept running on {VERSION}")),
        "{detail}"
    );
    // The one-line notice is on stderr too.
    assert!(stderr.contains("and was rolled back"), "{stderr}");
    // The same programs, never restarted: no stop-and-restore ran.
    assert_eq!(root.program_pid("work"), work_pid, "{}", root.log());
    assert_eq!(root.program_pid("second"), second_pid, "{}", root.log());
    assert!(
        root.screen("work").contains("MARK-BEFORE-UPDATE"),
        "{}",
        root.screen("work")
    );
    root.takes_input("work", "after-rollback");
    let log = root.log();
    assert!(log.contains("started the update standby"), "{log}");
    assert!(
        log.contains("pmuxd standby: rolling back the update"),
        "{log}"
    );
    // The process that took the hand-over ended; the previous release runs
    // in the standby's process.
    server.wait().unwrap();
    // Reported, then gone.
    assert_eq!(update_record::load(&root.socket()), Loaded::Missing);
    root.ok(&["stop"]);
}

#[test]
fn a_healthy_new_server_commits_and_the_standby_stands_down() {
    let root = Root::new("commit");
    let Serving {
        mut server,
        work_pid,
        ..
    } = serving(&root, None);
    let (result, _) = root.restart();
    assert_eq!(result["status"], "updated_live", "{result}\n{}", root.log());
    assert_eq!(root.program_pid("work"), work_pid);
    assert!(root.screen("work").contains("MARK-BEFORE-UPDATE"));
    root.takes_input("work", "after-commit");
    let log = root.log();
    assert!(log.contains("started the update standby"), "{log}");
    assert!(
        log.contains(&format!("the update to {VERSION} is committed")),
        "{log}"
    );
    assert!(!log.contains("rolling back"), "{log}");
    assert_eq!(update_record::load(&root.socket()), Loaded::Missing);
    root.standby_stands_down();
    // The server that took the hand-over is the same process.
    assert!(server.try_wait().unwrap().is_none());
    root.ok(&["stop"]);
    server.wait().unwrap();
}

#[test]
fn a_new_server_killed_as_it_starts_is_rolled_back_with_the_panes_kept() {
    let root = Root::new("kill-at-start");
    let before = serving(&root, Some("kill-at-start"));
    rolled_back_with_the_panes_kept(&root, before, "ended before it was found healthy");
}

#[test]
fn a_new_server_killed_after_adopting_is_rolled_back_with_the_panes_kept() {
    let root = Root::new("kill-after-adopt");
    let before = serving(&root, Some("kill-after-adopt"));
    rolled_back_with_the_panes_kept(&root, before, "ended before it was found healthy");
}

#[test]
fn a_new_server_that_hangs_is_stopped_at_the_deadline_and_rolled_back() {
    let root = Root::new("hang");
    let before = serving(&root, Some("hang-after-adopt"));
    rolled_back_with_the_panes_kept(
        &root,
        before,
        "was not found healthy by the trial's deadline",
    );
    assert!(
        root.log().contains("stopping the new server"),
        "{}",
        root.log()
    );
}

#[test]
fn a_new_server_that_refuses_the_record_is_rolled_back_with_the_panes_kept() {
    let root = Root::new("refuse");
    let before = serving(&root, Some("refuse-record"));
    rolled_back_with_the_panes_kept(&root, before, "ended before it was found healthy");
    assert!(
        root.log().contains("the live-update record was refused"),
        "{}",
        root.log()
    );
}

#[test]
fn a_failed_exec_of_the_new_release_is_rolled_back_with_the_panes_kept() {
    let root = Root::new("exec-fails");
    let before = serving(&root, Some("exec-fails"));
    rolled_back_with_the_panes_kept(&root, before, "ended before it was found healthy");
    assert!(
        root.log()
            .contains("the live update could not start the new server"),
        "{}",
        root.log()
    );
}

#[test]
fn a_program_that_ends_after_a_rollback_is_seen_to_end() {
    // After a rollback the programs' parent (the server that took the
    // hand-over) is gone, so the previous release cannot wait for them: it
    // must see the end without waiting for it as a child.
    let root = Root::new("exit-after-rollback");
    let Serving {
        mut server,
        work_pid,
        ..
    } = serving(&root, Some("kill-after-adopt"));
    let (result, _) = root.restart();
    assert_eq!(result["status"], "rolled_back", "{result}\n{}", root.log());
    server.wait().unwrap();
    // SAFETY: ends the pane's own program.
    assert_eq!(
        unsafe { libc::kill(work_pid as libc::pid_t, libc::SIGTERM) },
        0
    );
    // Each look is a separate `pmux ls`; no fixed wait between them.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let listing = root.ok(&["ls"]);
        let work = listing
            .split("session ")
            .find(|section| section.starts_with("work "))
            .unwrap_or_default()
            .to_owned();
        if work.contains("exited") {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the previous release never saw the program end:\n{listing}\n{}",
            root.log()
        );
    }
    root.ok(&["stop"]);
}

/// The login service starts pmuxd again when the server it started ends. If
/// the new release ends during its trial, that start finds the standby
/// holding the instance lock: it waits for the rollback and stands aside for
/// the previous release, which owns the lock from then on.
#[test]
fn a_start_during_the_trial_waits_for_the_rollback_and_stands_aside() {
    let root = Root::new("start-in-trial");
    let (mut server, log) = root.start_logged(Some("hang-after-adopt"));
    root.session_with_marker("work", "MARK-BEFORE-UPDATE");
    let work_pid = root.program_pid("work");
    std::thread::scope(|scope| {
        // A deadline far off: the rollback below comes from the new server
        // ending, not from the deadline.
        let restart = scope.spawn(|| root.restart_with_deadline("30000"));
        let standby: u32 = said(&log, "started the update standby (pid ")
            .split("(pid ")
            .nth(1)
            .and_then(|rest| rest.split(')').next())
            .and_then(|pid| pid.parse().ok())
            .expect("the standby's pid");
        let (mut again, again_said) = root.start_again();
        said(&again_said, "waiting for it to finish");
        // The new server ends, as a crash or the service stopping it would.
        // It is the process that took the hand-over.
        // SAFETY: the server was started by this test.
        assert_eq!(
            unsafe { libc::kill(server.id() as libc::pid_t, libc::SIGKILL) },
            0
        );
        server.wait().unwrap();
        said(&again_said, "this start is not needed");
        let status = again.wait().unwrap();
        assert!(status.success(), "{status}\n{}", root.log());
        let (result, _) = restart.join().unwrap();
        assert_eq!(result["status"], "rolled_back", "{result}\n{}", root.log());
        // The previous release serves the same program, in the standby's
        // process, and is recorded as the lock's owner there.
        assert_eq!(root.program_pid("work"), work_pid, "{}", root.log());
        root.takes_input("work", "after-rollback");
        assert_eq!(
            prismattyc_mux::daemon_lock::DaemonLock::recorded_holder_pid(&root.socket()),
            Some(standby),
            "{}",
            root.log()
        );
    });
    root.ok(&["stop"]);
}

#[test]
fn a_lost_commit_signal_does_not_roll_back_a_healthy_server() {
    let root = Root::new("drop-commit-signal");
    let Serving {
        mut server,
        work_pid,
        ..
    } = serving(&root, Some("drop-commit-signal"));
    let (result, _) = root.restart();
    assert_eq!(result["status"], "updated_live", "{result}\n{}", root.log());
    assert_eq!(root.program_pid("work"), work_pid);
    assert!(server.try_wait().unwrap().is_none(), "{}", root.log());
    // Without the wake-up the standby learns of the commit from the record,
    // which the restart may already have removed after reporting it.
    root.standby_stands_down();
    assert!(server.try_wait().unwrap().is_none(), "{}", root.log());
    root.ok(&["stop"]);
    server.wait().unwrap();
}

/// Install this build as the managed release, as the updater lays it out:
/// launchers for `pmux` and `pmuxd`, the other core binaries, and digests.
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
fn a_sound_installation_is_started_again_on_the_kept_panes() {
    let root = Root::new("managed");
    install_this_build(&root);
    let before = serving(&root, Some("kill-after-adopt"));
    rolled_back_with_the_panes_kept(&root, before, "ended before it was found healthy");
    let log = root.log();
    assert!(log.contains("pmuxd standby: starting"), "{log}");
    assert!(
        !log.contains("taking the panes back in this process"),
        "{log}"
    );
}

#[cfg(not(target_os = "macos"))]
#[test]
fn an_installation_that_changed_during_the_trial_is_not_started_and_the_standby_adopts() {
    let root = Root::new("tampered");
    install_this_build(&root);
    let before = serving(&root, Some("kill-after-adopt,tamper-target"));
    rolled_back_with_the_panes_kept(&root, before, "the standby took the panes back itself");
    let log = root.log();
    assert!(
        log.contains(&format!(
            "the installed {VERSION} failed its check at rollback"
        )),
        "{log}"
    );
    // Both digests are in the log: what was recorded, and what is there now.
    let line = log
        .lines()
        .find(|line| line.contains("pmux-attach changed since it was installed"))
        .unwrap_or_else(|| panic!("{log}"));
    assert_eq!(line.matches("sha256:").count(), 2, "{line}");
    assert!(
        log.contains("taking the panes back in this process"),
        "{log}"
    );
    assert!(!log.contains("pmuxd standby: starting"), "{log}");
}

/// The version a failing update moves to in the tests below.
const NEXT: &str = "9.9.9";

/// A stand-in for the next release's `pmuxd`: it answers the update's probe
/// as [`NEXT`], fails as it takes the sessions over, and otherwise runs
/// this build.
fn failing_next_pmuxd() -> String {
    format!(
        "#!/bin/sh\ncase \" $* \" in\n*\" --handoff-fd \"*) exit 1;;\n*\" --handoff-probe \"*) '{real}' \"$@\" | sed 's/\"{VERSION}\"/\"{NEXT}\"/g'; exit 0;;\nesac\nexec '{real}' \"$@\"\n",
        real = env!("CARGO_BIN_EXE_pmuxd")
    )
}

/// The restart's daemon results, in order.
fn daemon_results(stdout: &str) -> Vec<serde_json::Value> {
    let receipt: serde_json::Value = serde_json::from_str(
        stdout
            .lines()
            .rev()
            .find(|line| line.starts_with('{'))
            .unwrap_or("{}"),
    )
    .unwrap_or_else(|error| panic!("{error}: {stdout}"));
    receipt["components"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|component| component["component"] == "daemon")
        .cloned()
        .collect()
}

/// A server whose update to [`NEXT`] loses its new server, with no standby
/// keeping the sessions (as a release from before the standby). Returns the
/// restart's daemon results, its stderr, and the session's program pid
/// before and after.
fn lose_the_new_server(root: &Root) -> (Vec<serde_json::Value>, String, u32, u32) {
    let mut server = root.start(Some("no-standby"));
    root.ok(&[
        "new",
        "--no-attach",
        "work",
        "/bin/sh",
        "-c",
        "exec sleep 999",
    ]);
    let before = root.program_pid("work");
    let output = root.pmux_with(&["restart", "--daemon"], &[]);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    // The process that took the hand-over ended.
    server.wait().unwrap();
    let results = daemon_results(&stdout);
    let after = root.program_pid("work");
    (results, stderr, before, after)
}

/// An update to [`NEXT`] installed as the current release, with this build
/// kept as the release before it. Returns this build's installation.
#[cfg(not(target_os = "macos"))]
fn install_a_failing_next_release(root: &Root) -> PathBuf {
    use sha2::{Digest, Sha256};
    let kept = install_this_build(root);
    let target = prismattyc_mux::release_update::target().unwrap();
    let name = format!("v{NEXT}-{target}-1");
    let directory = root.updates().join(&name);
    std::fs::create_dir_all(&directory).unwrap();
    let mut digests = serde_json::Map::new();
    for binary in prismattyc_mux::release_update::BINARIES {
        let path = directory.join(binary);
        let body = match binary {
            "pmux" => format!("#!/bin/sh\nexec '{}' \"$@\"\n", env!("CARGO_BIN_EXE_pmux")),
            "pmuxd" => failing_next_pmuxd(),
            _ => format!("#!/bin/sh\necho {binary} {NEXT}\n"),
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
            "version": NEXT,
            "target": target,
            "bin_dir": root.0.join("bin"),
            "digests": digests,
        })
        .to_string(),
    )
    .unwrap();
    std::fs::remove_file(root.updates().join("current")).unwrap();
    std::os::unix::fs::symlink(&name, root.updates().join("current")).unwrap();
    std::os::unix::fs::symlink(kept.file_name().unwrap(), root.updates().join("previous")).unwrap();
    std::fs::canonicalize(kept).unwrap()
}

#[cfg(not(target_os = "macos"))]
#[test]
fn a_lost_hand_over_without_a_standby_goes_back_to_the_kept_release() {
    let root = Root::new("lost-back");
    let kept = install_a_failing_next_release(&root);
    let (results, stderr, before, after) = lose_the_new_server(&root);
    let rolled_back = results
        .iter()
        .find(|result| result["status"] == "rolled_back")
        .unwrap_or_else(|| panic!("{results:?}\n{stderr}\n{}", root.log()));
    assert_eq!(rolled_back["version"], VERSION, "{rolled_back}");
    assert_eq!(rolled_back["attempted"], NEXT, "{rolled_back}");
    assert_eq!(rolled_back["sessions"], "restored", "{rolled_back}");
    let detail = rolled_back["detail"].as_str().unwrap_or_default();
    assert!(
        detail.contains(&format!(
            "Your sessions were restored on {VERSION} from the saved workspace; their programs were started again"
        )),
        "{detail}"
    );
    assert!(stderr.contains("and was rolled back"), "{stderr}");
    // The kept release is the installed one again, and serves the session,
    // whose program was started again.
    assert_eq!(
        std::fs::canonicalize(root.updates().join("current")).unwrap(),
        kept
    );
    assert_ne!(after, before);
    root.ok(&["stop"]);
}

/// Without an installation kept by the updater there is nothing to go back
/// to: the sessions are restored on the new release, and the limited
/// protection is reported.
#[test]
fn a_lost_hand_over_on_an_unmanaged_build_restores_on_the_new_release_and_says_so() {
    let root = Root::new("lost-unmanaged");
    // The new release in the updater's place, with no receipt: this pmux
    // was not installed by the updater.
    let current = root.0.join("data/prismattyc/updates/current");
    std::fs::create_dir_all(&current).unwrap();
    std::fs::write(current.join("pmuxd"), failing_next_pmuxd()).unwrap();
    std::fs::set_permissions(
        current.join("pmuxd"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let (results, stderr, before, after) = lose_the_new_server(&root);
    assert!(
        !results
            .iter()
            .any(|result| result["status"] == "rolled_back"),
        "{results:?}"
    );
    let limited = results
        .iter()
        .find(|result| result["status"] == "limited_protection")
        .unwrap_or_else(|| panic!("{results:?}\n{stderr}\n{}", root.log()));
    let detail = limited["detail"].as_str().unwrap_or_default();
    assert!(
        detail.contains(&format!(
            "the sessions are restored on {NEXT} from the saved workspace"
        )) && detail.contains("not installed by pmux update"),
        "{detail}"
    );
    assert!(stderr.contains("limited update protection"), "{stderr}");
    assert_ne!(after, before);
    root.ok(&["stop"]);
}

/// Panes in the open-file test: each takes descriptors in every server that
/// holds it, the standby included.
const MANY_PANES: usize = 60;

/// The open-file soft limit the test runs the servers under, as a login
/// session may have.
const LOW_FILE_LIMIT: libc::rlim_t = 256;

/// A failed trial with [`MANY_PANES`] panes, each with a full scrollback,
/// the server started under a soft limit of [`LOW_FILE_LIMIT`] open files
/// (inherited by the new server and the standby): it is rolled back, every
/// program keeps running, and the server answers the first command after
/// the restart reports.
fn many_panes_rolled_back_under_a_low_file_limit(tag: &str, fault: &str) {
    use std::os::unix::process::CommandExt;
    let _alone = MACHINE.write().unwrap_or_else(PoisonError::into_inner);
    let root = Root::alone(tag);
    let mut command = root.server_command(Some(fault));
    // SAFETY: only setrlimit runs between fork and exec.
    unsafe {
        command.pre_exec(|| {
            let mut limit = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            limit.rlim_cur = LOW_FILE_LIMIT.min(limit.rlim_max);
            if libc::setrlimit(libc::RLIMIT_NOFILE, &limit) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let stderr = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.0.join("pmuxd.stderr"))
        .unwrap();
    let child =
        prismattyc_process::spawn(command.stdout(Stdio::piped()).stderr(stderr)).expect("spawn");
    let mut server = root.ready(child);
    let names: Vec<String> = (0..MANY_PANES).map(|n| format!("s{n}")).collect();
    for name in &names {
        root.ok(&[
            "new",
            "--no-attach",
            name,
            "/bin/sh",
            "-c",
            "seq 1 20000; exec sleep 999",
        ]);
    }
    // Every scrollback is full before the update. Each look reads a pane;
    // no fixed wait.
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    for name in &names {
        while !root.screen(name).contains("\n20000") {
            assert!(
                std::time::Instant::now() < deadline,
                "{name} never filled its scrollback"
            );
        }
    }
    let before: Vec<u32> = names.iter().map(|name| root.program_pid(name)).collect();
    let (result, _) = root.restart();
    assert_eq!(result["status"], "rolled_back", "{result}\n{}", root.log());
    let after: Vec<u32> = names.iter().map(|name| root.program_pid(name)).collect();
    assert_eq!(after, before, "{}", root.log());
    let log = root.log();
    assert!(!log.contains("Too many open files"), "{log}");
    assert!(
        !log.contains("taking the panes back in this process"),
        "{log}"
    );
    server.wait().unwrap();
    root.ok(&["stop"]);
}

#[test]
fn many_panes_under_a_low_file_limit_are_kept_when_the_new_server_is_killed_as_it_starts() {
    many_panes_rolled_back_under_a_low_file_limit("fd-start", "kill-at-start");
}

#[test]
fn many_panes_under_a_low_file_limit_are_kept_when_the_new_server_is_killed_after_adopting() {
    many_panes_rolled_back_under_a_low_file_limit("fd-adopt", "kill-after-adopt");
}
