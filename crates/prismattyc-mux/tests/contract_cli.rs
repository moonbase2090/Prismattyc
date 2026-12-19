//! Golden CLI contract tests for `pmux` (Phase 0, Brief A).
//!
//! Exercises the real `pmux` and `pmuxd` binaries strictly against a scratch
//! socket and scratch data directory so the live daemon is never touched.

use std::process::{Command, Output, Stdio};

mod support;
use support::clear_command_env;

const HELP_VERBS: &str = include_str!("fixtures/contract/pmux_help_verbs.txt");
const MAIL_HELP_VERBS: &str = include_str!("fixtures/contract/pmux_mail_help_verbs.txt");

fn run_pmux_no_socket(args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_pmux"));
    clear_command_env(&mut command);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    prismattyc_process::spawn(&mut command)
        .and_then(std::process::Child::wait_with_output)
        .expect("run pmux")
}

#[test]
fn pmux_help_lists_all_contract_verbs() {
    let output = run_pmux_no_socket(&["--help"]);
    assert!(
        output.status.success(),
        "pmux --help failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    for verb in HELP_VERBS.lines().map(str::trim).filter(|l| !l.is_empty()) {
        assert!(
            stdout.contains(verb),
            "pmux --help missing contract verb/clause `{verb}`"
        );
    }
}

#[test]
fn pmux_mail_help_lists_all_contract_verbs() {
    let output = run_pmux_no_socket(&["mail", "--help"]);
    assert!(
        output.status.success(),
        "pmux mail --help failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    for verb in MAIL_HELP_VERBS
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
    {
        assert!(
            stdout.contains(verb),
            "pmux mail --help missing contract verb `{verb}`"
        );
    }
}

#[cfg(unix)]
mod unix_scratch_cli {
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Output, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use serde_json::Value;

    use crate::support::{accepts_connections, clear_command_env};

    fn scratch_paths() -> (PathBuf, PathBuf) {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let socket = std::env::temp_dir().join(format!("pmux-contract-cli-{pid}-{id}.sock"));
        let data = std::env::temp_dir().join(format!("pmux-contract-cli-data-{pid}-{id}"));
        let _ = std::fs::remove_file(&socket);
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).expect("create scratch data dir");
        (socket, data)
    }

    struct ScratchDaemon {
        child: Child,
        socket: PathBuf,
        data: PathBuf,
    }

    impl Drop for ScratchDaemon {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = std::fs::remove_file(&self.socket);
            let _ = std::fs::remove_dir_all(&self.data);
        }
    }

    fn start_scratch_daemon() -> ScratchDaemon {
        let (socket, data) = scratch_paths();
        let mut command = Command::new(env!("CARGO_BIN_EXE_pmuxd"));
        clear_command_env(&mut command);
        let child = prismattyc_process::spawn(
            command
                .arg("--socket")
                .arg(&socket)
                .args(["--", "/bin/sh", "-c", "exec sleep 999"])
                .env("XDG_DATA_HOME", &data)
                .env("PMUX_SESSION_AGENTS", data.join("session-agents.json"))
                .stdout(Stdio::null())
                .stderr(Stdio::null()),
        )
        .expect("spawn scratch pmuxd");

        let guard = ScratchDaemon {
            child,
            socket: socket.clone(),
            data,
        };
        for _ in 0..100 {
            if accepts_connections(&socket) {
                return guard;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("scratch pmuxd did not bind {}", socket.display());
    }

    fn pmux_on(socket: &Path, args: &[&str]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pmux"));
        clear_command_env(&mut command);
        command
            .env_remove("PMUX_AGENT")
            .arg("--socket")
            .arg(socket)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        prismattyc_process::spawn(&mut command)
            .and_then(Child::wait_with_output)
            .expect("run pmux")
    }

    #[test]
    fn pane_list_json_matches_contract_fields_and_types() {
        let daemon = start_scratch_daemon();
        let output = pmux_on(&daemon.socket, &["pane", "list", "--json"]);
        assert!(
            output.status.success(),
            "pmux pane list --json failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let parsed: Value =
            serde_json::from_slice(&output.stdout).expect("pane list --json must be valid JSON");
        let items = parsed
            .as_array()
            .expect("pane list --json must be a top-level array");
        assert!(
            !items.is_empty(),
            "scratch daemon should report at least one pane"
        );
        for item in items {
            let obj = item.as_object().expect("pane entry must be an object");
            assert!(
                obj.get("session_id").and_then(Value::as_u64).is_some(),
                "missing u64 session_id: {item}"
            );
            assert!(
                obj.get("session_name").and_then(Value::as_str).is_some(),
                "missing string session_name: {item}"
            );
            assert!(
                obj.get("window_id").and_then(Value::as_u64).is_some(),
                "missing u64 window_id: {item}"
            );
            assert!(
                obj.get("window_title").and_then(Value::as_str).is_some(),
                "missing string window_title: {item}"
            );
            assert!(
                obj.get("pane_id").and_then(Value::as_u64).is_some(),
                "missing u64 pane_id: {item}"
            );
            assert!(
                obj.get("process").and_then(Value::as_str).is_some(),
                "missing string process: {item}"
            );
            assert!(
                obj.get("cwd").and_then(Value::as_str).is_some(),
                "missing string cwd: {item}"
            );
            assert!(
                obj.get("child_alive").and_then(Value::as_bool).is_some(),
                "missing bool child_alive: {item}"
            );
        }
    }

    #[test]
    fn status_output_matches_contract_keys() {
        let daemon = start_scratch_daemon();
        let output = pmux_on(&daemon.socket, &["status"]);
        assert!(
            output.status.success(),
            "pmux status failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut saw_socket = false;
        let mut saw_running = false;
        let mut saw_pid = false;
        for line in stdout.lines() {
            if let Some((k, v)) = line.split_once(':') {
                match k.trim() {
                    "socket" if !v.trim().is_empty() => saw_socket = true,
                    "status" if v.trim().eq_ignore_ascii_case("running") => saw_running = true,
                    "pid" if v.trim().parse::<u32>().is_ok() => saw_pid = true,
                    _ => {}
                }
            }
        }
        assert!(saw_socket, "pmux status missing socket key:\n{stdout}");
        assert!(
            saw_running,
            "pmux status missing status: running:\n{stdout}"
        );
        assert!(saw_pid, "pmux status missing numeric pid:\n{stdout}");
    }

    #[test]
    fn mail_claim_json_matches_contract_shape() {
        let daemon = start_scratch_daemon();
        let send = pmux_on(
            &daemon.socket,
            &[
                "mail",
                "--as",
                "sender-1",
                "send",
                "receiver-1",
                "--summary",
                "contract check",
                "--body",
                "hello scratch mailbox",
            ],
        );
        assert!(
            send.status.success(),
            "pmux mail send failed: {}",
            String::from_utf8_lossy(&send.stderr)
        );

        let claim = pmux_on(
            &daemon.socket,
            &["mail", "--as", "receiver-1", "claim", "--json"],
        );
        assert!(
            claim.status.success(),
            "pmux mail claim --json failed: {}",
            String::from_utf8_lossy(&claim.stderr)
        );
        let parsed: Value =
            serde_json::from_slice(&claim.stdout).expect("mail claim --json must be valid JSON");
        let letters = parsed
            .get("letters")
            .and_then(Value::as_array)
            .expect("mail claim --json must contain a letters array");
        assert_eq!(letters.len(), 1, "expected 1 claimed letter: {parsed}");
        let letter = letters[0].as_object().expect("letter must be an object");
        let id = letter
            .get("id")
            .and_then(Value::as_str)
            .expect("letter must have string id");
        assert!(
            id.starts_with("msg:") && id.len() == 24,
            "letter id must follow msg:{{seq:020}} format, got {id}"
        );
        assert_eq!(letter.get("from").and_then(Value::as_str), Some("sender-1"));
        assert_eq!(letter.get("to").and_then(Value::as_str), Some("receiver-1"));
        assert_eq!(
            letter.get("summary").and_then(Value::as_str),
            Some("contract check")
        );
        assert_eq!(
            letter.get("body").and_then(Value::as_str),
            Some("hello scratch mailbox")
        );
    }
}
