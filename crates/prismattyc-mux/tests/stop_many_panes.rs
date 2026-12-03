//! `pmux stop` of a daemon that still has many panes must let it exit.
//! A stop that signals the daemon first never writes the shutdown marker.

#![cfg(unix)]

use std::fs::File;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

mod support;
use support::{accepts_connections, clear_command_env};

const PANES: usize = 50;
const HANGUP_MARK: &str = "pmux-stop-many-hangup";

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
    std::fs::create_dir_all(dir.join("ready")).unwrap();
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

fn pid_alive(pid: u32) -> bool {
    let mut command = Command::new("/bin/kill");
    command
        .args(["-0", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    prismattyc_process::status(&mut command).is_ok_and(|status| status.success())
}

fn ready_pids(dir: &Path) -> Vec<u32> {
    let mut pids = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return pids;
    };
    for entry in entries.flatten() {
        let Ok(text) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        if let Ok(pid) = text.trim().parse::<u32>() {
            if pid > 1 {
                pids.push(pid);
            }
        }
    }
    pids.sort_unstable();
    pids.dedup();
    pids
}

fn kill_pid(pid: u32) {
    let mut command = Command::new("/bin/kill");
    command
        .args(["-KILL", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let _ = prismattyc_process::status(&mut command);
}

struct ServerGuard {
    child: Option<Child>,
    root: PathBuf,
}

impl Drop for ServerGuard {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
        for pid in ready_pids(&self.root.join("ready")) {
            kill_pid(pid);
        }
        let mut command = Command::new("/usr/bin/pkill");
        command
            .args(["-KILL", "-f", HANGUP_MARK])
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let _ = prismattyc_process::status(&mut command);
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Ignore hangup, record this pid, then become `sleep`. The pid stays the
/// same across `exec`, and an ignored SIGHUP survives it, so the process is
/// still there when shutdown signals it.
fn pane_script(ready: &Path) -> String {
    format!(
        "trap '' HUP; echo $$ > '{}'; exec sleep 30 # {HANGUP_MARK}",
        ready.display()
    )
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
        .stdout(Stdio::null())
        .stderr(Stdio::from(err))
        .process_group(0);
    let child = prismattyc_process::spawn(&mut command).expect("spawn pmuxd");
    let guard = ServerGuard {
        child: Some(child),
        root: root.to_path_buf(),
    };
    let ready = Instant::now() + Duration::from_secs(10);
    while Instant::now() < ready {
        if accepts_connections(&socket) {
            return guard;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!(
        "server did not publish {}: {}",
        socket.display(),
        std::fs::read_to_string(root.join("daemon.err")).unwrap_or_default()
    );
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

fn wait_until_panes_stay_up(root: &Path) -> Vec<u32> {
    let ready_dir = root.join("ready");
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut last = Vec::new();
    while Instant::now() < deadline {
        last = ready_pids(&ready_dir);
        if last.len() == PANES && last.iter().copied().all(pid_alive) {
            std::thread::sleep(Duration::from_millis(200));
            last = ready_pids(&ready_dir);
            if last.len() == PANES && last.iter().copied().all(pid_alive) {
                return last;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!(
        "expected {PANES} live panes, found {} ({last:?})\n{}",
        last.iter().copied().filter(|&pid| pid_alive(pid)).count(),
        std::fs::read_to_string(root.join("daemon.err")).unwrap_or_default()
    );
}

#[test]
fn stop_with_many_panes_exits_cleanly_and_marks_the_shutdown() {
    let root = temp_root();
    let mut guard = start_server(&root);
    for index in 0..PANES {
        let name = format!("pane-{index}");
        let script = pane_script(&root.join("ready").join(index.to_string()));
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
    let pids = wait_until_panes_stay_up(&root);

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
    let still_alive = pids.iter().copied().filter(|&pid| pid_alive(pid)).count();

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
