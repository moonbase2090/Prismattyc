//! `pmux wait` against a real server: exit codes, signals, timeouts, panes
//! that already ended or were closed, several panes, a stopped server and a
//! live update in the middle of a wait.
#![cfg(unix)]

mod support;

use std::io::BufRead;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};

struct Root(PathBuf);

impl Root {
    fn new(tag: &str) -> Self {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "pmux-wait-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["run", "home", "config", "data"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::fs::set_permissions(root.join("run"), std::fs::Permissions::from_mode(0o700)).unwrap();
        let stub = root.join("host-stub");
        std::fs::write(&stub, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self(root)
    }

    fn socket(&self) -> PathBuf {
        self.0.join("run").join("pmux.sock")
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
    }

    fn start(&self) -> Child {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pmuxd"));
        self.isolate(&mut command);
        let stderr = std::fs::File::create(self.0.join("pmuxd.stderr")).unwrap();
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
        assert_eq!(ready.trim_end(), self.socket().display().to_string());
        child
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = prismattyc_process::capture_command(env!("CARGO_BIN_EXE_pmux"));
        self.isolate(&mut command);
        command
            .arg("--socket")
            .arg(self.socket())
            .args(args)
            .stdin(Stdio::null());
        command
    }

    fn pmux(&self, args: &[&str]) -> Output {
        prismattyc_process::spawn(&mut self.command(args))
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

    /// Start `pmux wait ARGS` without waiting for it. A wait that would
    /// never end fails the test at 60 s rather than hanging it.
    fn wait(&self, args: &[&str]) -> Waiting {
        let limit: &[&str] = if args.contains(&"--timeout") {
            &[]
        } else {
            &["--timeout", "60s"]
        };
        let mut command = self.command(&[&["wait"][..], args, limit].concat());
        command.env("PMUX_TEST_WAIT_READY", "1");
        let mut child =
            prismattyc_process::spawn(command.stdout(Stdio::piped()).stderr(Stdio::piped()))
                .expect("run pmux wait");
        let stderr = std::io::BufReader::new(child.stderr.take().unwrap());
        Waiting {
            child,
            stderr,
            said: String::new(),
        }
    }

    /// A session whose program waits for one line, then runs `then` with
    /// that line in `$line`. Returns its pane ID.
    fn pane(&self, name: &str, then: &str) -> String {
        let script = format!("read -r line; {then}");
        self.ok(&["new", "--no-attach", name, "/bin/sh", "-c", &script]);
        let list: serde_json::Value =
            serde_json::from_str(&self.ok(&["pane", "list", "--json", "--session", name])).unwrap();
        list[0]["pane_id"].as_u64().unwrap().to_string()
    }

    /// Give the program in `pane` its line.
    fn release(&self, pane: &str, line: &str) {
        self.ok(&["send", pane, line, "--enter"]);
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

/// A running `pmux wait`.
struct Waiting {
    child: Child,
    stderr: std::io::BufReader<std::process::ChildStderr>,
    said: String,
}

impl Waiting {
    /// Block until the wait has looked at its panes and follows the event
    /// stream, so what the test does next reaches it through the stream.
    fn following(&mut self) {
        loop {
            let mut line = String::new();
            let read = self.stderr.read_line(&mut line).unwrap();
            self.said.push_str(&line);
            assert!(read > 0, "pmux wait ended early: {}", self.said);
            if line.contains("pmux wait: following") {
                return;
            }
        }
    }
}

fn finished(mut waiting: Waiting) -> (i32, String, String) {
    let mut rest = String::new();
    std::io::Read::read_to_string(&mut waiting.stderr, &mut rest).unwrap();
    waiting.said.push_str(&rest);
    let output = waiting.child.wait_with_output().unwrap();
    (
        output.status.code().expect("pmux wait exited normally"),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        waiting.said,
    )
}

fn json_lines(stdout: &str) -> Vec<serde_json::Value> {
    stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn a_wait_returns_the_programs_exit_code() {
    let root = Root::new("code");
    let mut server = root.start();
    let clean = root.pane("clean", "exit 0");
    let failing = root.pane("failing", "exit \"$line\"");

    let mut waiting = root.wait(&[&clean]);
    waiting.following();
    root.release(&clean, "go");
    assert_eq!(finished(waiting).0, 0);

    let mut waiting = root.wait(&[&failing, "--json"]);
    waiting.following();
    root.release(&failing, "7");
    let (status, stdout, stderr) = finished(waiting);
    assert_eq!(status, 7, "{stderr}");
    let report = &json_lines(&stdout)[0];
    assert_eq!(report["pane"].as_u64().unwrap().to_string(), failing);
    assert_eq!(report["exit_code"], 7);
    assert_eq!(report["reason"], "exited");
    assert_eq!(report["session_name"], "failing");

    // The pane keeps its program's exit, so a later wait answers at once
    // without following the stream.
    let (status, _, stderr) = finished(root.wait(&[&failing]));
    assert_eq!(status, 7);
    assert!(!stderr.contains("following"), "{stderr}");
    root.ok(&["stop"]);
    server.wait().unwrap();
}

#[test]
fn a_wait_and_pane_inspect_take_a_label_as_well_as_an_id() {
    let root = Root::new("label");
    let mut server = root.start();
    let pane = root.pane("jobs", "exit \"$line\"");
    root.ok(&["label", &pane, "build"]);

    // SESSION:LABEL names the pane while it runs; a bare label finds the
    // exit it left behind. Both report the pane id and the program's status.
    let mut waiting = root.wait(&["jobs:build", "--json"]);
    waiting.following();
    root.release(&pane, "5");
    let (status, stdout, stderr) = finished(waiting);
    assert_eq!(status, 5, "{stderr}");
    assert_eq!(
        json_lines(&stdout)[0]["pane"].as_u64().unwrap().to_string(),
        pane
    );
    let (status, stdout, stderr) = finished(root.wait(&["build", "--json"]));
    assert_eq!(status, 5, "{stderr}");
    assert_eq!(
        json_lines(&stdout)[0]["pane"].as_u64().unwrap().to_string(),
        pane
    );

    let inspected: serde_json::Value =
        serde_json::from_str(&root.ok(&["pane", "inspect", "jobs:build", "--json"])).unwrap();
    assert_eq!(inspected["pane_id"].as_u64().unwrap().to_string(), pane);
    let bare: serde_json::Value =
        serde_json::from_str(&root.ok(&["pane", "inspect", "build", "--json"])).unwrap();
    assert_eq!(bare["pane_id"], inspected["pane_id"]);

    // A label nothing carries is a bad target (2), and inspect fails.
    let (status, _, stderr) = finished(root.wait(&["jobs:nothing"]));
    assert_eq!(status, 2, "{stderr}");
    assert!(stderr.contains("nothing"), "{stderr}");
    let missing = root.pmux(&["pane", "inspect", "jobs:nothing", "--json"]);
    assert!(!missing.status.success());
    root.ok(&["stop"]);
    server.wait().unwrap();
}

#[test]
fn a_program_killed_by_a_signal_gives_128_plus_its_number() {
    let root = Root::new("signal");
    let mut server = root.start();
    let pane = root.pane("killed", "kill -TERM $$");
    let mut waiting = root.wait(&[&pane, "--json"]);
    waiting.following();
    root.release(&pane, "go");
    let (status, stdout, stderr) = finished(waiting);
    assert_eq!(status, 128 + libc::SIGTERM, "{stderr}");
    let report = &json_lines(&stdout)[0];
    assert!(report["signal"].is_string(), "{report}");
    assert!(report["exit_code"].is_null(), "{report}");
    assert_eq!(report["reason"], "exited");
    root.ok(&["stop"]);
    server.wait().unwrap();
}

#[test]
fn a_wait_that_runs_out_of_time_says_so_and_leaves_the_program_running() {
    let root = Root::new("timeout");
    let mut server = root.start();
    let pane = root.pane("slow", "exit 0");
    let (status, stdout, stderr) = finished(root.wait(&[&pane, "--timeout", "300ms", "--json"]));
    assert_eq!(status, 124, "{stderr}");
    assert_eq!(json_lines(&stdout)[0]["reason"], "timeout");
    let inspected: serde_json::Value =
        serde_json::from_str(&root.ok(&["pane", "inspect", &pane, "--json"])).unwrap();
    assert_eq!(inspected["child_alive"], true);
    root.ok(&["stop"]);
    server.wait().unwrap();
}

#[test]
fn a_missing_pane_or_bad_arguments_exit_2() {
    let root = Root::new("bad");
    let mut server = root.start();
    let pane = root.pane("one", "exit 0");
    for args in [
        &["987654"][..],
        &["not-a-pane"],
        &[&pane, &pane],
        &[&pane, "--timeout", "soon"],
    ] {
        let (status, _, stderr) = finished(root.wait(args));
        assert_eq!(status, 2, "{args:?}: {stderr}");
    }
    root.ok(&["stop"]);
    server.wait().unwrap();
}

#[test]
fn a_wait_names_its_panes_by_label() {
    let root = Root::new("label");
    let mut server = root.start();
    let work = root.pane("work", "exit \"$line\"");
    let play = root.pane("play", "exit 0");
    let tests = root.pane("checks", "exit \"$line\"");
    root.ok(&["label", &work, "build"]);
    root.ok(&["label", &play, "build"]);
    root.ok(&["label", &tests, "tests"]);

    let mut waiting = root.wait(&["work:build", "--json"]);
    waiting.following();
    root.release(&work, "5");
    let (status, stdout, stderr) = finished(waiting);
    assert_eq!(status, 5, "{stderr}");
    let report = &json_lines(&stdout)[0];
    assert_eq!(report["pane"].as_u64().unwrap().to_string(), work);
    assert_eq!(report["target"], "work:build");

    let mut waiting = root.wait(&["tests"]);
    waiting.following();
    root.release(&tests, "9");
    assert_eq!(finished(waiting).0, 9);

    // A label held in two sessions names neither; the error lists both.
    let (status, _, stderr) = finished(root.wait(&["build"]));
    assert_eq!(status, 2, "{stderr}");
    assert!(
        stderr.contains(&format!("work:build (pane {work})")),
        "{stderr}"
    );
    assert!(
        stderr.contains(&format!("play:build (pane {play})")),
        "{stderr}"
    );
    let (status, _, stderr) = finished(root.wait(&["work:nope"]));
    assert_eq!(status, 2, "{stderr}");
    assert!(stderr.contains("no pane labeled"), "{stderr}");
    root.ok(&["stop"]);
    server.wait().unwrap();
}

#[test]
fn a_pane_closed_before_its_program_exits_is_reported_as_closed() {
    let root = Root::new("closed");
    let mut server = root.start();
    let pane = root.pane("doomed", "exit 0");
    let mut waiting = root.wait(&[&pane, "--json"]);
    waiting.following();
    root.ok(&["stop", "doomed"]);
    let (status, stdout, stderr) = finished(waiting);
    assert_eq!(status, 1, "{stderr}");
    assert_eq!(json_lines(&stdout)[0]["reason"], "closed");
    root.ok(&["stop"]);
    server.wait().unwrap();
}

#[test]
fn any_returns_the_first_pane_to_exit_and_all_the_first_failure() {
    let root = Root::new("several");
    let mut server = root.start();
    let first = root.pane("first", "exit \"$line\"");
    let second = root.pane("second", "exit \"$line\"");

    let mut any = root.wait(&[&first, &second, "--any"]);
    any.following();
    root.release(&second, "3");
    let (status, stdout, stderr) = finished(any);
    assert_eq!(status, 3, "{stderr}");
    assert_eq!(stdout.trim(), second);

    let mut all = root.wait(&[&first, &second, "--all", "--json"]);
    all.following();
    root.release(&first, "0");
    let (status, stdout, stderr) = finished(all);
    assert_eq!(status, 3, "{stderr}");
    let reports = json_lines(&stdout);
    assert_eq!(reports.len(), 2);
    assert_eq!(reports[0]["exit_code"], 0);
    assert_eq!(reports[1]["exit_code"], 3);
    root.ok(&["stop"]);
    server.wait().unwrap();
}

#[test]
fn a_stopped_server_ends_the_wait_with_status_1() {
    let root = Root::new("stopped");
    let mut server = root.start();
    let pane = root.pane("orphan", "exit 0");
    let mut waiting = root.wait(&[&pane, "--json"]);
    waiting.following();
    root.ok(&["stop"]);
    server.wait().unwrap();
    // A stop frees the instance lock for good, so the wait need not sit out
    // the 30 s it allows a live update to bring the next server up.
    let stopped = std::time::Instant::now();
    let (status, stdout, stderr) = finished(waiting);
    assert!(
        stopped.elapsed() < std::time::Duration::from_secs(10),
        "a stopped server took {:?} to report",
        stopped.elapsed()
    );
    assert_eq!(status, 1, "{stderr}");
    assert_eq!(json_lines(&stdout)[0]["reason"], "server_stopped");
}

#[test]
fn a_wait_follows_its_pane_through_a_live_update() {
    let root = Root::new("update");
    let mut server = root.start();
    let pane = root.pane("kept", "exit \"$line\"");
    let mut waiting = root.wait(&[&pane]);
    waiting.following();
    let receipt = root.ok(&["restart", "--daemon"]);
    assert!(receipt.contains("\"updated_live\""), "{receipt}");
    // The wait lost the old server, found the new one and follows again.
    waiting.following();
    root.release(&pane, "6");
    let (status, _, stderr) = finished(waiting);
    assert_eq!(status, 6, "{stderr}");
    root.ok(&["stop"]);
    let _ = server.wait();
}
