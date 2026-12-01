//! `pmux resume set` against a private server: a program that cannot speak
//! OSC 7577 itself reports its resume command, and a restart brings it back.

#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

mod support;
use support::clear_command_env;

fn temp_root(kind: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "pmux-{kind}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    for sub in ["home", "config", "data", "state"] {
        std::fs::create_dir_all(dir.join(sub)).unwrap();
    }
    dir
}

fn isolate(command: &mut Command, root: &Path) {
    clear_command_env(command);
    command
        .env("HOME", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env(
            "PRISMATTYC_CONFIG",
            root.join("config").join("prismattyc.toml"),
        )
        .env("PRISMATTYC_NO_LOGIN_SERVICE", "1")
        .env_remove("OSC7577_TOKEN");
}

fn pmux(socket: &Path, root: &Path, args: &[&str]) -> Output {
    let mut command = prismattyc_process::capture_command(env!("CARGO_BIN_EXE_pmux"));
    isolate(&mut command, root);
    command
        .arg("--socket")
        .arg(socket)
        .args(args)
        .stdin(Stdio::null());
    prismattyc_process::spawn(&mut command)
        .and_then(Child::wait_with_output)
        .expect("run pmux")
}

fn ok(output: &Output) -> String {
    assert!(
        output.status.success(),
        "pmux failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

struct Server {
    child: Child,
    socket: PathBuf,
    root: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        if self.socket.exists() {
            let _ = pmux(&self.socket, &self.root, &["stop"]);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start_server(root: &Path) -> Server {
    let socket = root.join("pmux.sock");
    std::fs::write(
        root.join("config").join("prismattyc.toml"),
        "start_at_login = true\n[mux]\nlive_update = false\nspace_open_runs_commands = \"all\"\nresume_trusted = [\"bash\"]\nshell = \"/bin/bash\"\n",
    )
    .unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_pmuxd"));
    isolate(&mut command, root);
    let child = prismattyc_process::spawn(
        command
            .arg("--socket")
            .arg(&socket)
            .args(["--", "/bin/sh", "-c", "exec sleep 999"])
            .stdout(Stdio::null())
            .stderr(Stdio::null()),
    )
    .expect("spawn pmuxd");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !support::accepts_connections(&socket) {
        assert!(
            Instant::now() < deadline,
            "pmuxd never accepted connections"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    Server {
        child,
        socket,
        root: root.to_path_buf(),
    }
}

fn write_executable(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn wait_for_file(path: &Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Ok(text) = std::fs::read_to_string(path) {
            if !text.is_empty() {
                return text;
            }
        }
        assert!(
            Instant::now() < deadline,
            "{} never appeared",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn restart(socket: &Path, root: &Path) {
    let output = ok(&pmux(
        socket,
        root,
        &[
            "restart",
            "--daemon",
            "--stop-sessions",
            "--worker",
            "--json",
        ],
    ));
    assert!(
        output.contains("\"status\":\"restarted\"")
            || output.contains("\"status\":\"updated_live\""),
        "{output}"
    );
}

/// Marker scripts the pane reports as its resume command. Each leaves a
/// file named for itself, so the test sees which one ran.
fn marker_script(root: &Path, name: &str) -> PathBuf {
    let path = root.join("state").join(format!("{name}.sh"));
    let marker = root.join("state").join(format!("{name}.ran"));
    write_executable(
        &path,
        &format!(
            "#!/bin/bash\necho {name} > '{}'\nexec sleep 60\n",
            marker.display()
        ),
    );
    path
}

/// A pane running an interactive bash that types each of `lines`, then
/// signals through a file. The pane's shell is the program that reports.
fn start_pane(server: &Server, root: &Path, lines: &[String]) {
    let ready = root.join("state").join("ready");
    ok(&pmux(&server.socket, root, &["new", "--no-attach", "work"]));
    let mut lines = lines.to_vec();
    lines.push(format!("echo ready > '{}'", ready.display()));
    for line in lines {
        ok(&pmux(
            &server.socket,
            root,
            &["send", "2", &line, "--enter", "--force"],
        ));
        std::thread::sleep(Duration::from_millis(300));
    }
    wait_for_file(&ready);
}

#[test]
fn a_reported_resume_command_runs_again_after_a_restart() {
    let root = temp_root("resume-set");
    let server = start_server(&root);
    let wanted = marker_script(&root, "wanted");
    let pmux_bin = env!("CARGO_BIN_EXE_pmux");
    start_pane(
        &server,
        &root,
        &[format!(
            "'{pmux_bin}' resume set --cwd '{}' -- /bin/bash '{}'",
            root.join("state").display(),
            wanted.display()
        )],
    );
    assert!(!root.join("state/wanted.ran").exists());

    restart(&server.socket, &root);

    assert_eq!(
        wait_for_file(&root.join("state/wanted.ran")).trim(),
        "wanted"
    );
    drop(server);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_report_that_is_cleared_is_not_resumed() {
    let root = temp_root("resume-clear");
    let server = start_server(&root);
    let gone = marker_script(&root, "gone");
    let pmux_bin = env!("CARGO_BIN_EXE_pmux");
    start_pane(
        &server,
        &root,
        &[
            format!("'{pmux_bin}' resume set -- /bin/bash '{}'", gone.display()),
            format!("'{pmux_bin}' resume set --clear"),
        ],
    );

    restart(&server.socket, &root);

    std::thread::sleep(Duration::from_secs(5));
    assert!(
        !root.join("state/gone.ran").exists(),
        "a cleared record must not be resumed"
    );
    drop(server);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_report_signed_without_the_pane_token_is_rejected() {
    let root = temp_root("resume-forged");
    let server = start_server(&root);
    let wanted = marker_script(&root, "wanted");
    let forged = marker_script(&root, "forged");
    let pmux_bin = env!("CARGO_BIN_EXE_pmux");
    start_pane(
        &server,
        &root,
        &[
            format!(
                "'{pmux_bin}' resume set -- /bin/bash '{}'",
                wanted.display()
            ),
            format!(
                "OSC7577_TOKEN=not-the-pane-token '{pmux_bin}' resume set -- /bin/bash '{}'",
                forged.display()
            ),
        ],
    );

    restart(&server.socket, &root);

    assert_eq!(
        wait_for_file(&root.join("state/wanted.ran")).trim(),
        "wanted"
    );
    assert!(
        !root.join("state/forged.ran").exists(),
        "the forged report must not replace the pane's record"
    );
    drop(server);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn without_a_pane_token_the_verb_says_so_and_reports_nothing() {
    let root = temp_root("resume-no-token");
    let socket = root.join("pmux.sock");
    let output = pmux(&socket, &root, &["resume", "set", "--", "sh", "-c", "true"]);
    assert!(!output.status.success());
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(message.contains("OSC7577_TOKEN is not set"), "{message}");
    std::fs::remove_dir_all(root).unwrap();
}
