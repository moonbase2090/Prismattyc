//! `pmux resume set` against a private server: a program that cannot speak
//! OSC 7577 itself reports its resume command, and a restart brings it back.

#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::Duration;

use prismattyc_mux::{space_team::TeamClient, ControlRequest, PROTOCOL_VERSION};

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
    let mut child = prismattyc_process::spawn(
        command
            .arg("--socket")
            .arg(&socket)
            .args(["--", "/bin/sh", "-c", "exec sleep 999"])
            .stdout(Stdio::piped())
            .stderr(
                std::fs::File::create(root.join("state").join("pmuxd.err"))
                    .map(Stdio::from)
                    .unwrap_or_else(|_| Stdio::null()),
            ),
    )
    .expect("spawn pmuxd");
    let mut ready = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut ready)
        .expect("pmuxd announces readiness");
    assert_eq!(ready.trim(), socket.display().to_string());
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

/// A named pipe the test reads to learn that something happened.
fn signal(root: &Path, name: &str) -> PathBuf {
    let path = root.join("state").join(name);
    let status = prismattyc_process::status(Command::new("mkfifo").arg(&path)).unwrap();
    assert!(status.success(), "mkfifo {} failed", path.display());
    path
}

/// Block until something writes a line to `fifo`, and return it.
fn wait_signal(fifo: &Path) -> String {
    let path = fifo.to_path_buf();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        if let Ok(file) = std::fs::File::open(&path) {
            let _ = BufReader::new(file).read_line(&mut line);
        }
        let _ = sender.send(line);
    });
    receiver
        .recv_timeout(Duration::from_secs(60))
        .unwrap_or_else(|_| {
            panic!(
                "{} never signalled\n{}",
                fifo.display(),
                diagnostics(fifo.parent().and_then(Path::parent).unwrap_or(fifo))
            )
        })
}

/// What the server logged and the workspace it saved, for a failure message.
fn diagnostics(root: &Path) -> String {
    fn saved(dir: &Path, out: &mut String) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                saved(&path, out);
            } else if path
                .file_name()
                .is_some_and(|name| name == "workspace.json")
            {
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                out.push_str(&format!("saved workspace:\n{text}\n"));
            }
        }
    }
    let mut out = String::new();
    let log = std::fs::read_to_string(root.join("state").join("pmuxd.err")).unwrap_or_default();
    out.push_str(&format!("server log:\n{log}\n"));
    out.push_str(&format!(
        "live resume record: {:?}\n",
        pane_record(&root.join("pmux.sock"), Duration::ZERO)
    ));
    saved(root, &mut out);
    out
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

/// A script the pane reports as its resume command. When it runs it writes
/// its name to `fifo`, so the test sees which one ran.
fn marker_script(root: &Path, name: &str, fifo: &Path) -> PathBuf {
    let path = root.join("state").join(format!("{name}.sh"));
    write_executable(
        &path,
        &format!(
            "#!/bin/bash\necho {name} > '{}'\nexec sleep 60\n",
            fifo.display()
        ),
    );
    path
}

fn start_pane(server: &Server) {
    ok(&pmux(
        &server.socket,
        &server.root,
        &["new", "--no-attach", "work"],
    ));
}

fn pane_record(
    socket: &Path,
    timeout: Duration,
) -> anyhow::Result<Option<prismattyc_mux::program_resume::ResumeRecord>> {
    let mut client = TeamClient::connect(socket)?;
    client.call(|request_id, client_id| ControlRequest::AcquireLease {
        version: PROTOCOL_VERSION,
        request_id,
        client_id,
        pane_id: 2,
    })?;
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let pane = client
            .snapshot()?
            .sessions
            .into_iter()
            .flat_map(|s| s.windows)
            .flat_map(|w| w.panes)
            .find(|p| p.id == 2)
            .ok_or_else(|| anyhow::anyhow!("work pane missing from snapshot"))?;
        if pane.resume.is_some() || std::time::Instant::now() >= deadline {
            return Ok(pane.resume);
        }
        std::thread::yield_now();
    }
}

// A terminal status query follows the report on the same PTY stream. Its
// reply lets us inspect the daemon's record after it consumed that report.
fn send_and_check_record(server: &Server, command: &str, phase: &str, wanted: &Path) {
    let ready = signal(&server.root, phase);
    let line = format!(
        r#"{command} && printf '\033[5n' && IFS= read -rs -d n reply && printf '%s\n' "$reply" > '{}'"#,
        ready.display()
    );
    ok(&pmux(
        &server.socket,
        &server.root,
        &["send", "2", &line, "--literal", "--enter", "--force"],
    ));
    assert_eq!(
        wait_signal(&ready).trim_end(),
        "\x1b[0",
        "terminal status after {phase}"
    );
    assert_eq!(
        pane_record(&server.socket, Duration::from_secs(5))
            .expect("pane snapshot")
            .map(|record| record.argv),
        Some(vec!["/bin/bash".into(), wanted.to_str().unwrap().into()]),
        "record after {phase}: {}",
        diagnostics(&server.root)
    );
}

#[test]
fn a_reported_resume_command_runs_again_after_a_restart() {
    let root = temp_root("resume-set");
    let server = start_server(&root);
    let ran = signal(&root, "wanted");
    let wanted = marker_script(&root, "wanted", &ran);
    let pmux_bin = env!("CARGO_BIN_EXE_pmux");
    start_pane(&server);
    send_and_check_record(
        &server,
        &format!(
            "'{pmux_bin}' resume set --cwd '{}' -- /bin/bash '{}'",
            root.join("state").display(),
            wanted.display()
        ),
        "valid",
        &wanted,
    );

    restart(&server.socket, &root);

    assert_eq!(wait_signal(&ran).trim(), "wanted");
    drop(server);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_report_signed_without_the_pane_token_does_not_replace_the_record() {
    let root = temp_root("resume-forged");
    let server = start_server(&root);
    let ran = signal(&root, "ran");
    let wanted = marker_script(&root, "wanted", &ran);
    let forged = marker_script(&root, "forged", &ran);
    let pmux_bin = env!("CARGO_BIN_EXE_pmux");
    start_pane(&server);
    send_and_check_record(
        &server,
        &format!(
            "'{pmux_bin}' resume set -- /bin/bash '{}'",
            wanted.display()
        ),
        "valid",
        &wanted,
    );
    send_and_check_record(
        &server,
        &format!(
            "OSC7577_TOKEN=not-the-pane-token '{pmux_bin}' resume set -- /bin/bash '{}'",
            forged.display()
        ),
        "invalid",
        &wanted,
    );

    restart(&server.socket, &root);

    assert_eq!(
        wait_signal(&ran).trim(),
        "wanted",
        "the forged report must not replace the pane's record"
    );
    drop(server);
    std::fs::remove_dir_all(root).unwrap();
}

/// The resume record of pane 2 in the workspace saved under `root`.
fn saved_record(root: &Path) -> Option<serde_json::Value> {
    fn find(dir: &Path) -> Option<PathBuf> {
        for entry in std::fs::read_dir(dir).ok()?.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if let Some(found) = find(&path) {
                    return Some(found);
                }
            } else if path
                .file_name()
                .is_some_and(|name| name == "workspace.json")
            {
                return Some(path);
            }
        }
        None
    }
    let path = find(&root.join("data")).expect("a saved workspace");
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    saved["sessions"]
        .as_array()?
        .iter()
        .flat_map(|session| session["windows"].as_array().cloned().unwrap_or_default())
        .flat_map(|window| window["panes"].as_array().cloned().unwrap_or_default())
        .find(|pane| pane["id"] == 2)
        .and_then(|pane| pane.get("resume_record").cloned())
        .filter(|record| !record.is_null())
}

/// SIGTERM is an orderly stop: the server saves the workspace before it
/// ends. A replacement or a clear the server read just before is in that
/// save. Periodic checkpoints are on (`start_at_login`), and the file is read
/// after the server ended, so it is the last one written.
#[test]
fn the_save_when_the_system_stops_the_server_keeps_the_last_report() {
    let pmux_bin = env!("CARGO_BIN_EXE_pmux");
    for case in ["replace", "clear"] {
        let root = temp_root(&format!("resume-stop-{case}"));
        let mut server = start_server(&root);
        let first = marker_script(&root, "first", &signal(&root, "first-ran"));
        let replaced = marker_script(&root, "replaced", &signal(&root, "replaced-ran"));
        start_pane(&server);
        send_and_check_record(
            &server,
            &format!("'{pmux_bin}' resume set -- /bin/bash '{}'", first.display()),
            "first",
            &first,
        );
        let last = match case {
            "replace" => format!(
                "'{pmux_bin}' resume set -- /bin/bash '{}'",
                replaced.display()
            ),
            _ => format!("'{pmux_bin}' resume set --clear --pid $$"),
        };
        // The status reply shows the server read the report; the stop follows at once.
        let line = format!(
            r#"{last} && printf '\033[5n' && IFS= read -rs -d n reply && kill -TERM {}"#,
            server.child.id()
        );
        ok(&pmux(
            &server.socket,
            &server.root,
            &["send", "2", &line, "--literal", "--enter", "--force"],
        ));
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        loop {
            if server.child.try_wait().unwrap().is_some() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the server did not stop\n{}",
                diagnostics(&root)
            );
            std::thread::yield_now();
        }
        let log = std::fs::read_to_string(root.join("state").join("pmuxd.err")).unwrap();
        assert!(log.contains("sessions before stopping"), "{log}");
        let record = saved_record(&root);
        match case {
            "replace" => assert_eq!(
                record.as_ref().map(|record| record["argv"].clone()),
                Some(serde_json::json!(["/bin/bash", replaced.to_str().unwrap()])),
                "{log}"
            ),
            _ => assert_eq!(record, None, "{log}"),
        }
        drop(server);
        std::fs::remove_dir_all(root).unwrap();
    }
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
