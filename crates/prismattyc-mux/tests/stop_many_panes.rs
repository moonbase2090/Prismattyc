//! `pmux stop` of a daemon that still has many panes must let it exit.
//! A stop that signals the daemon first never writes the shutdown marker.

#![cfg(unix)]

use std::fs::File;
use std::io::{BufRead, BufReader};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

mod support;
use support::{accepts_connections, clear_command_env};

const PANES: usize = 50;

fn temp_root() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "pmux-stop-many-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("home")).unwrap();
    std::fs::create_dir_all(dir.join("config")).unwrap();
    std::fs::create_dir_all(dir.join("data")).unwrap();
    dir
}

fn isolate(command: &mut Command, root: &Path) {
    clear_command_env(command);
    command
        .env("HOME", root.join("home"))
        .env("PATH", "/usr/bin:/bin")
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env(
            "PRISMATTYC_CONFIG",
            root.join("config").join("prismattyc.toml"),
        )
        .env("PRISMATTYC_NO_LOGIN_SERVICE", "1")
        .env("PRISMATTYC_UNSUPERVISED", "1")
        .env_remove("PMUX_AGENT")
        .env_remove("PRISMATTYC_REPO")
        .env_remove("PMUX_ATTACH")
        .env_remove("PRISMATTYC_HOST")
        .env_remove("PRISMATTYC_SPACES_SOCKET")
        .env_remove("PMUX_TUTORIAL_PACK")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY");
}

/// When `pid` started, as `ps` reports it, or `None` once it has exited.
/// A pid and its start time name one process; a reused pid has another.
fn started_at(pid: u32) -> Option<String> {
    let mut command = prismattyc_process::capture_command("/bin/ps");
    command.args(["-o", "lstart=", "-p", &pid.to_string()]);
    let output = prismattyc_process::spawn(&mut command)
        .and_then(std::process::Child::wait_with_output)
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (output.status.success() && !text.is_empty()).then_some(text)
}

/// A pane program this fixture started.
struct Pane {
    pid: u32,
    started: String,
}

impl Pane {
    fn alive(&self) -> bool {
        started_at(self.pid).as_ref() == Some(&self.started)
    }
}

struct ServerGuard {
    child: Option<Child>,
    root: PathBuf,
    /// The pane programs this fixture saw start. Teardown signals only these,
    /// and only while each pid still names the process that reported it.
    panes: Vec<Pane>,
}

impl Drop for ServerGuard {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
        for pane in &self.panes {
            if pane.alive() {
                let mut command = Command::new("/bin/kill");
                command
                    .args(["-KILL", &pane.pid.to_string()])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                let _ = prismattyc_process::status(&mut command);
            }
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Ignore hangup, report this pid through `ready`, then become `sleep`. The
/// pid stays the same across `exec`, and an ignored SIGHUP survives it, so
/// the process is still there when shutdown signals it.
fn pane_script(ready: &Path) -> String {
    format!(
        "trap '' HUP; echo $$ > '{}'; exec sleep 30",
        ready.display()
    )
}

/// The FIFO panes report on, and the pids they report. The read end is
/// opened read-write, so it never sees end-of-file between two panes.
fn ready_reports(fifo: &Path) -> mpsc::Receiver<u32> {
    let made = prismattyc_process::status(Command::new("mkfifo").arg(fifo)).expect("run mkfifo");
    assert!(made.success(), "mkfifo {} failed", fifo.display());
    let reader = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(fifo)
        .expect("open ready fifo");
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(reader).lines() {
            let Ok(line) = line else { return };
            if let Ok(pid) = line.trim().parse::<u32>() {
                if sender.send(pid).is_err() {
                    return;
                }
            }
        }
    });
    receiver
}

fn start_server(root: &Path) -> ServerGuard {
    let socket = root.join("pmux.sock");
    let err = File::create(root.join("daemon.err")).expect("daemon stderr");
    let mut command = Command::new(env!("CARGO_BIN_EXE_pmuxd"));
    isolate(&mut command, root);
    command
        .arg("--socket")
        .arg(&socket)
        .args(["--", "/bin/sleep", "999"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(err))
        .process_group(0);
    let mut child = prismattyc_process::spawn(&mut command).expect("spawn pmuxd");
    // pmuxd prints its socket path once it accepts connections.
    let stdout = child.stdout.take().expect("pmuxd stdout");
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { return };
            let _ = sender.send(line);
        }
    });
    let guard = ServerGuard {
        child: Some(child),
        root: root.to_path_buf(),
        panes: Vec::new(),
    };
    let expected = socket.display().to_string();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match receiver.recv_timeout(left) {
            Ok(line) if line.trim() == expected => break,
            Ok(_) => {}
            Err(_) => panic!(
                "server did not publish {}: {}",
                socket.display(),
                std::fs::read_to_string(root.join("daemon.err")).unwrap_or_default()
            ),
        }
    }
    assert!(
        accepts_connections(&socket),
        "{} does not accept",
        socket.display()
    );
    guard
}

fn pmux(root: &Path, args: &[&str]) -> Output {
    let mut command = prismattyc_process::capture_command(env!("CARGO_BIN_EXE_pmux"));
    isolate(&mut command, root);
    command
        .arg("--socket")
        .arg(root.join("pmux.sock"))
        .args(args)
        .current_dir(root);
    prismattyc_process::spawn(&mut command)
        .and_then(std::process::Child::wait_with_output)
        .expect("run pmux")
}

/// Wait for every pane to report, recording each one on `guard` as it does.
fn wait_until_panes_report(guard: &mut ServerGuard, reports: &mpsc::Receiver<u32>) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while guard.panes.len() < PANES {
        let left = deadline.saturating_duration_since(Instant::now());
        let Ok(pid) = reports.recv_timeout(left) else {
            panic!(
                "expected {PANES} panes to report, got {}\n{}",
                guard.panes.len(),
                std::fs::read_to_string(guard.root.join("daemon.err")).unwrap_or_default()
            );
        };
        let started = started_at(pid).unwrap_or_else(|| panic!("pane pid {pid} exited at once"));
        guard.panes.push(Pane { pid, started });
    }
    let alive = guard.panes.iter().filter(|pane| pane.alive()).count();
    assert_eq!(alive, PANES, "panes exited before the stop");
}

#[test]
fn stop_with_many_panes_exits_cleanly_and_marks_the_shutdown() {
    let root = temp_root();
    let mut guard = start_server(&root);
    let fifo = root.join("ready.fifo");
    let reports = ready_reports(&fifo);
    for index in 0..PANES {
        let name = format!("pane-{index}");
        let script = pane_script(&fifo);
        let output = pmux(
            &root,
            &["new", "--no-attach", &name, "--", "/bin/sh", "-c", &script],
        );
        assert!(
            output.status.success(),
            "pane {index} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    wait_until_panes_report(&mut guard, &reports);

    // An attached client that is idle when the stop comes. Its connection
    // can still be open when the daemon exits, and the panes must end anyway.
    let idle_client =
        std::os::unix::net::UnixStream::connect(root.join("pmux.sock")).expect("connect");
    let started = Instant::now();
    let stop = pmux(&root, &["stop"]);
    let elapsed = started.elapsed();
    let status = guard
        .child
        .take()
        .expect("daemon")
        .wait()
        .expect("wait for daemon");
    let marker = std::fs::read_to_string(root.join("pmux.sock").with_extension("stopped"))
        .unwrap_or_default();
    let daemon_err = std::fs::read_to_string(root.join("daemon.err")).unwrap_or_default();
    let still_alive = guard.panes.iter().filter(|pane| pane.alive()).count();
    drop(idle_client);

    assert!(
        stop.status.success(),
        "pmux stop failed in {elapsed:?}: {} {daemon_err}",
        String::from_utf8_lossy(&stop.stderr)
    );
    assert!(
        status.success(),
        "daemon status {status:?} signal {:?} after {elapsed:?} {daemon_err}",
        status.signal()
    );
    assert!(
        status.signal().is_none(),
        "daemon was signalled ({status:?}) after {elapsed:?} {daemon_err}"
    );
    assert!(
        marker.contains("intentional shutdown"),
        "missing shutdown marker: {marker:?}"
    );
    assert_eq!(
        still_alive, 0,
        "{still_alive} panes still running after stop ({elapsed:?})"
    );
    assert!(
        elapsed < Duration::from_secs(25),
        "stopping {PANES} panes took {elapsed:?}"
    );
}
