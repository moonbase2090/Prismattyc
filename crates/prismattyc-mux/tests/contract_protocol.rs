//! Golden control-protocol and socket-resolution contract tests (Phase 0, Brief A).
//!
//! Runs strictly against a scratch `pmuxd` socket and never touches the live daemon.

use prismattyc_mux::{default_socket_path, PROTOCOL_VERSION};

mod support;

#[test]
fn protocol_generation_is_one_by_default() {
    #[cfg(not(feature = "test-next-generation"))]
    assert_eq!(PROTOCOL_VERSION, 1);
    #[cfg(feature = "test-next-generation")]
    assert_eq!(PROTOCOL_VERSION, 2);
}

#[test]
fn default_socket_path_follows_instance_and_validation_rules() {
    let default_path = default_socket_path("default").expect("default socket path");
    assert_eq!(
        default_path.file_name().and_then(|n| n.to_str()),
        Some("pmux.sock")
    );

    let named_path = default_socket_path("work").expect("named socket path");
    assert_eq!(
        named_path.file_name().and_then(|n| n.to_str()),
        Some("pmux-work.sock")
    );
    assert_eq!(default_path.parent(), named_path.parent());

    assert!(
        default_socket_path("../escape").is_err(),
        "path separators in instance names must be rejected"
    );
    assert!(
        default_socket_path("a/b").is_err(),
        "slashes in instance names must be rejected"
    );
}

#[cfg(unix)]
mod unix_scratch_protocol {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use prismattyc_mux::PROTOCOL_VERSION;
    use serde_json::{json, Value};

    use crate::support::{accepts_connections, clear_command_env};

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
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let socket = std::env::temp_dir().join(format!("pmux-contract-proto-{pid}-{id}.sock"));
        let data = std::env::temp_dir().join(format!("pmux-contract-proto-data-{pid}-{id}"));
        let _ = std::fs::remove_file(&socket);
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).expect("create scratch data dir");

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

    fn send_json_request(socket: &PathBuf, req: &Value) -> Value {
        let mut stream = UnixStream::connect(socket).expect("connect to scratch pmuxd");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("set read timeout");
        let line = serde_json::to_string(req).expect("serialize request");
        stream.write_all(line.as_bytes()).expect("write request");
        stream.write_all(b"\n").expect("write newline");
        stream.flush().expect("flush request");

        let mut reader = BufReader::new(stream);
        let mut reply = String::new();
        reader.read_line(&mut reply).expect("read response line");
        serde_json::from_str(&reply).expect("response must be valid JSON")
    }

    #[test]
    fn hello_and_server_info_wire_replies_match_contract() {
        let daemon = start_scratch_daemon();

        let hello_reply = send_json_request(
            &daemon.socket,
            &json!({
                "type": "hello",
                "version": PROTOCOL_VERSION,
                "request_id": 1,
            }),
        );
        assert_eq!(
            hello_reply.get("version").and_then(Value::as_u64),
            Some(u64::from(PROTOCOL_VERSION)),
            "hello reply must echo protocol generation: {hello_reply}"
        );
        assert_eq!(
            hello_reply.get("request_id").and_then(Value::as_u64),
            Some(1),
            "hello reply must echo request_id: {hello_reply}"
        );
        assert_eq!(
            hello_reply.get("status").and_then(Value::as_str),
            Some("ok"),
            "hello reply must succeed: {hello_reply}"
        );
        let hello_resp = hello_reply
            .get("response")
            .and_then(Value::as_object)
            .expect("hello reply must contain response object");
        assert_eq!(
            hello_resp.get("kind").and_then(Value::as_str),
            Some("hello"),
            "hello response kind mismatch: {hello_reply}"
        );
        assert_eq!(
            hello_resp.get("generation").and_then(Value::as_u64),
            Some(u64::from(PROTOCOL_VERSION)),
            "hello response missing generation: {hello_reply}"
        );
        assert!(
            hello_resp
                .get("package_version")
                .and_then(Value::as_str)
                .is_some(),
            "hello response missing package_version: {hello_reply}"
        );
        assert!(
            hello_resp
                .get("features")
                .and_then(Value::as_array)
                .is_some(),
            "hello response missing features array: {hello_reply}"
        );

        let info_reply = send_json_request(
            &daemon.socket,
            &json!({
                "type": "server_info",
                "version": PROTOCOL_VERSION,
                "request_id": 2,
            }),
        );
        assert_eq!(
            info_reply.get("version").and_then(Value::as_u64),
            Some(u64::from(PROTOCOL_VERSION)),
            "server_info reply must carry protocol generation: {info_reply}"
        );
        assert_eq!(
            info_reply.get("request_id").and_then(Value::as_u64),
            Some(2),
            "server_info reply must echo request_id: {info_reply}"
        );
        assert_eq!(
            info_reply.get("status").and_then(Value::as_str),
            Some("ok"),
            "server_info reply must succeed: {info_reply}"
        );
        let info_resp = info_reply
            .get("response")
            .and_then(Value::as_object)
            .expect("server_info reply must contain response object");
        assert_eq!(
            info_resp.get("kind").and_then(Value::as_str),
            Some("server_info"),
            "server_info response kind mismatch: {info_reply}"
        );
        assert!(
            info_resp
                .get("package_version")
                .and_then(Value::as_str)
                .is_some(),
            "server_info response missing package_version: {info_reply}"
        );
        assert!(
            info_resp.get("pid").and_then(Value::as_u64).is_some(),
            "server_info response missing pid: {info_reply}"
        );
    }
}
