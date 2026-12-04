//! (story 2.1): `pmux mail <verb>` against a real `pmuxd` — the
//! Mailbox CLI UX on the Mail* protocol. Drives the actual
//! `pmux` binary so parsing, identity, wire format, and output rendering
//! are all exercised the way agents and scripts will call it.

#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::Duration;

use prismattyc_core::test_time_budget;
use prismattyc_mux::{
    ControlRequest, ControlResponse, ControlResponseBody, ControlResponseData, PROTOCOL_VERSION,
};

mod support;
use support::clear_command_env;

fn socket_path() -> PathBuf {
    // A per-process atomic counter guarantees a distinct socket per test.
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    std::env::temp_dir().join(format!(
        "pmux-mailcli-{}-{}.sock",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ))
}

fn data_dir() -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "pmux-mailcli-data-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct ServerGuard {
    child: Child,
    socket: PathBuf,
    data: PathBuf,
}

impl Drop for ServerGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.socket);
        let _ = std::fs::remove_dir_all(&self.data);
    }
}

fn start_server(socket: &Path, data: &Path) -> ServerGuard {
    start_server_with(socket, data, &[])
}

fn start_server_with(socket: &Path, data: &Path, envs: &[(&str, &str)]) -> ServerGuard {
    let mut command = Command::new(env!("CARGO_BIN_EXE_pmuxd"));
    clear_command_env(&mut command);
    command.envs(envs.iter().copied());
    let guard = ServerGuard {
        child: prismattyc_process::spawn(
            command
                .arg("--socket")
                .arg(socket)
                .args(["--", "/bin/sh", "-c", "exec sleep 999"])
                .env("XDG_DATA_HOME", data)
                .env("PMUX_SESSION_AGENTS", data.join("session-agents.json"))
                .stdout(Stdio::null())
                .stderr(Stdio::null()),
        )
        .expect("spawn pmuxd"),
        socket: socket.to_path_buf(),
        data: data.to_path_buf(),
    };
    for _ in 0..100 {
        if support::accepts_connections(socket) {
            return guard;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("server did not publish {}", socket.display());
}

/// Run `pmux --socket <socket> <args>` with a scrubbed identity
/// environment: no inherited PMUX_AGENT / PRISMATTYC_PANE_ID may leak into
/// the resolution order under test.
fn pmux(socket: &Path, args: &[&str]) -> Output {
    let mut command = prismattyc_process::capture_command(env!("CARGO_BIN_EXE_pmux"));
    clear_command_env(&mut command);
    prismattyc_process::spawn(
        command
            .arg("--socket")
            .arg(socket)
            .args(args)
            .env_remove("PMUX_AGENT")
            .env_remove("PRISMATTYC_PANE_ID")
            .stdin(Stdio::null()),
    )
    .and_then(std::process::Child::wait_with_output)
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

#[test]
fn mail_verbs_roundtrip_through_the_cli() {
    let socket = socket_path();
    let data = data_dir();
    let _server = start_server(&socket, &data);

    // An agent-bound session to receive mail.
    let out = ok(&pmux(
        &socket,
        &[
            "new",
            "--no-attach",
            "--agent",
            "kiro-pm",
            "pm",
            "--",
            "/bin/sh",
            "-c",
            "exec sleep 999",
        ],
    ));
    assert!(out.contains("created session \"pm\""), "{out}");

    // No identity anywhere: a usage error, not a guess.
    let output = pmux(&socket, &["mail", "inbox"]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("no identity"),
        "{output:?}"
    );

    // send → inbox → claim --ids → commit → inbox drained.
    let out = ok(&pmux(
        &socket,
        &[
            "mail",
            "--as",
            "kiro-sb",
            "send",
            "kiro-pm",
            "--summary",
            "cli dogfood",
            "--body",
            "over the wire",
        ],
    ));
    assert!(out.contains("sent: msg:"), "{out}");
    assert!(out.contains("(depth 1)"), "{out}");

    let out = ok(&pmux(&socket, &["mail", "--as", "kiro-pm", "inbox"]));
    assert!(out.contains("open: 1 held: 0"), "{out}");

    let out = ok(&pmux(
        &socket,
        &["mail", "--as", "kiro-pm", "claim", "--ids"],
    ));
    let id = out.trim().to_string();
    assert!(id.starts_with("msg:"), "{out}");

    // claim --json renders one JSON line with the letter fields.
    let output = pmux(&socket, &["mail", "--as", "kiro-pm", "claim", "--json"]);
    let out = ok(&output);
    assert!(out.trim_start().starts_with('{'), "{out}");

    let out = ok(&pmux(&socket, &["mail", "--as", "kiro-pm", "commit", &id]));
    assert!(out.contains("committed: 1"), "{out}");

    let out = ok(&pmux(&socket, &["mail", "--as", "kiro-pm", "inbox"]));
    assert!(out.contains("open: 0 held: 0"), "{out}");

    // alias + who + send-via-alias.
    let out = ok(&pmux(&socket, &["mail", "--as", "kiro-pm", "alias", "pm"]));
    assert!(out.contains("aliased: pm -> kiro-pm"), "{out}");

    let out = ok(&pmux(&socket, &["mail", "--as", "kiro-sb", "who"]));
    assert!(out.contains("kiro-pm"), "{out}");
    assert!(out.contains("aliases: pm"), "{out}");

    let out = ok(&pmux(
        &socket,
        &[
            "mail",
            "--as",
            "kiro-sb",
            "send",
            "pm",
            "--summary",
            "via alias",
        ],
    ));
    assert!(out.contains("sent: msg:"), "{out}");

    // release returns a held letter to open.
    let out = ok(&pmux(
        &socket,
        &["mail", "--as", "kiro-pm", "claim", "--ids"],
    ));
    let id = out.trim().to_string();
    let out = ok(&pmux(&socket, &["mail", "--as", "kiro-pm", "release", &id]));
    assert!(out.contains("released: 1"), "{out}");
    let out = ok(&pmux(&socket, &["mail", "--as", "kiro-pm", "inbox"]));
    assert!(out.contains("open: 1 held: 0"), "{out}");

    // status needs no identity and lists bound agents.
    let out = ok(&pmux(&socket, &["mail", "status"]));
    assert!(out.contains("daemon:  reachable"), "{out}");
    assert!(out.contains("kiro-pm"), "{out}");

    // broadcast reaches every bound agent but the sender.
    let out = ok(&pmux(
        &socket,
        &[
            "mail",
            "--as",
            "kiro-sb",
            "broadcast",
            "--summary",
            "all hands",
        ],
    ));
    assert!(out.contains("broadcasted: 1 (kiro-pm)"), "{out}");
}

#[test]
fn status_set_requires_pane_and_roundtrips() {
    let socket = socket_path();
    let data = data_dir();
    let _server = start_server(&socket, &data);

    let missing = pmux(&socket, &["status-set", "hello"]);
    assert!(!missing.status.success());
    let err = String::from_utf8_lossy(&missing.stderr);
    assert!(err.contains("not inside a pmux pane"), "{err}");

    let created = ok(&pmux(
        &socket,
        &[
            "new",
            "--no-attach",
            "work",
            "--",
            "/bin/sh",
            "-c",
            "exec sleep 999",
        ],
    ));
    let pane = created
        .split("pane ")
        .nth(1)
        .and_then(|rest| rest.split(')').next())
        .expect("pane id in create output");
    let mut command = prismattyc_process::capture_command(env!("CARGO_BIN_EXE_pmux"));
    clear_command_env(&mut command);
    let set = prismattyc_process::spawn(
        command
            .arg("--socket")
            .arg(&socket)
            .args(["status-set", "build ok"])
            .env_remove("PMUX_AGENT")
            .env("PRISMATTYC_PANE_ID", pane)
            .stdin(Stdio::null()),
    )
    .and_then(std::process::Child::wait_with_output)
    .expect("status-set");
    assert!(
        set.status.success(),
        "{}{}",
        String::from_utf8_lossy(&set.stdout),
        String::from_utf8_lossy(&set.stderr)
    );
    let stream = UnixStream::connect(&socket).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut writer = stream.try_clone().unwrap();
    let mut reader = BufReader::new(stream);
    let mut rid = 1u64;
    let mut req = |make: fn(u64) -> ControlRequest| {
        let request = make(rid);
        rid += 1;
        serde_json::to_writer(&mut writer, &request).unwrap();
        writer.write_all(b"\n").unwrap();
        writer.flush().unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let response: ControlResponse = serde_json::from_str(&line).unwrap();
        match response.body {
            ControlResponseBody::Ok { response } => response,
            ControlResponseBody::Error { error } => panic!("{error:?}"),
        }
    };
    let _ = req(|request_id| ControlRequest::RegisterClient {
        version: PROTOCOL_VERSION,
        request_id,
    });
    let ControlResponseData::Snapshot { snapshot } = req(|request_id| ControlRequest::Snapshot {
        version: PROTOCOL_VERSION,
        request_id,
    }) else {
        panic!("expected Snapshot");
    };
    let pane_id: u64 = pane.parse().unwrap();
    let status = snapshot
        .sessions
        .iter()
        .flat_map(|session| session.windows.iter())
        .flat_map(|window| window.panes.iter())
        .find(|p| p.id == pane_id)
        .and_then(|p| p.status.as_deref());
    assert_eq!(status, Some("build ok"));
}

#[test]
fn mail_watch_blocks_server_side_and_wakes_on_send() {
    let socket = socket_path();
    let data = data_dir();
    let _server = start_server(&socket, &data);

    let out = ok(&pmux(
        &socket,
        &[
            "new",
            "--no-attach",
            "--agent",
            "kiro-pm",
            "pm",
            "--",
            "/bin/sh",
            "-c",
            "exec sleep 999",
        ],
    ));
    assert!(out.contains("created session"), "{out}");

    // Timeout path: no mail, exit 1.
    let output = pmux(
        &socket,
        &["mail", "--as", "kiro-pm", "watch", "--timeout", "1"],
    );
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stdout.contains("open: 0"), "{output:?}");
    let rendered = format!("{stdout}{stderr}");
    let lower = rendered.to_ascii_lowercase();
    assert!(
        !lower.contains("stalled") && !lower.contains("dead") && !rendered.contains("exited"),
        "a quiet mailbox is not a dead daemon: {output:?}"
    );

    // Wake path: a send 200ms in must wake the parked wait (exit 0) well
    // before the 5s timeout — the condvar, not the clock, ends the wait.
    let wake_socket = socket.clone();
    let sender = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        pmux(
            &wake_socket,
            &[
                "mail",
                "--as",
                "kiro-sb",
                "send",
                "kiro-pm",
                "--summary",
                "wake",
            ],
        )
    });
    let started = std::time::Instant::now();
    let output = pmux(
        &socket,
        &["mail", "--as", "kiro-pm", "watch", "--timeout", "5"],
    );
    let elapsed = started.elapsed();
    sender.join().unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("open: 1"),
        "{output:?}"
    );
    assert!(
        elapsed < test_time_budget(Duration::from_secs(4)),
        "watch must wake on the ring, not run to timeout ({elapsed:?})"
    );
}

#[test]
fn mail_watch_reports_when_the_daemon_exits() {
    let socket = socket_path();
    let data = data_dir();
    let mut server = start_server(&socket, &data);

    let mut command = prismattyc_process::capture_command(env!("CARGO_BIN_EXE_pmux"));
    clear_command_env(&mut command);
    let mut child = prismattyc_process::spawn(
        command
            .arg("--socket")
            .arg(&socket)
            .args(["mail", "--as", "kiro-pm", "watch", "--timeout", "30"])
            .env_remove("PMUX_AGENT")
            .env_remove("PRISMATTYC_PANE_ID")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    )
    .expect("spawn mail watch");
    let watcher = child.id();
    let connected = std::time::Instant::now();
    while !watcher_connected_to_daemon(watcher, &socket) {
        if connected.elapsed() > Duration::from_secs(2) || child.try_wait().ok().flatten().is_some()
        {
            let output = child.wait_with_output().expect("watch output");
            panic!(
                "watcher never connected: status {:?} stdout {} stderr {}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        std::thread::yield_now();
    }
    let killed = std::time::Instant::now();
    let _ = server.child.kill();
    let _ = server.child.wait();
    let output = child.wait_with_output().expect("watch output");
    let elapsed = killed.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "daemon exit must not wait out the mail budget ({elapsed:?})"
    );
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("pmuxd exited while this client was connected"),
        "{output:?}"
    );
    assert!(
        !stderr.to_ascii_lowercase().contains("stalled"),
        "{output:?}"
    );
    assert!(output.stdout.is_empty(), "{output:?}");
}

#[test]
fn a_full_daemon_says_so_instead_of_claiming_it_exited() {
    let socket = socket_path();
    let data = data_dir();
    let mut server = start_server_with(&socket, &data, &[("PMUX_MAX_CONTROL_CLIENTS", "2")]);
    // Two answered pings prove both connections hold a server slot. The
    // readiness probe's own connection can still hold one for a moment, so a
    // refusal here is retried until that slot is released.
    let budget = test_time_budget(Duration::from_secs(5));
    let started = std::time::Instant::now();
    let mut held: Vec<UnixStream> = Vec::new();
    while held.len() < 2 {
        let mut stream = UnixStream::connect(&socket).expect("connect");
        let response = roundtrip(
            &mut stream,
            &ControlRequest::Ping {
                version: PROTOCOL_VERSION,
                request_id: 1,
            },
        );
        match response.body {
            ControlResponseBody::Ok { .. } => held.push(stream),
            ControlResponseBody::Error { ref error }
                if response.request_id == 0
                    && error.message.contains("limit of 2 control connections")
                    && started.elapsed() < budget =>
            {
                std::thread::yield_now();
            }
            _ => panic!("{response:?}"),
        }
    }
    let output = pmux(&socket, &["ls"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{output:?}");
    assert!(
        stderr.contains("pmuxd is serving its limit of 2 control connections"),
        "{output:?}"
    );
    assert!(!stderr.contains("pmuxd exited"), "{output:?}");
    assert!(
        server.child.try_wait().expect("daemon status").is_none(),
        "the refusal must not stop the daemon"
    );
    drop(held);
}

/// Sends one request and reads one response line. A refused connection may
/// already be closed when the request is written; its refusal is still waiting
/// to be read, so a broken pipe on the write is not the answer.
fn roundtrip(stream: &mut UnixStream, request: &ControlRequest) -> ControlResponse {
    let mut bytes = serde_json::to_vec(request).expect("encode request");
    bytes.push(b'\n');
    if let Err(error) = stream.write_all(&bytes) {
        assert!(
            matches!(
                error.kind(),
                std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
            ),
            "write request: {error:?}"
        );
    }
    let mut line = String::new();
    BufReader::new(stream.try_clone().expect("clone stream"))
        .read_line(&mut line)
        .expect("read response");
    serde_json::from_str(&line).expect("decode response")
}

/// True once `pid` has a connected unix socket for this control path.
///
/// Any socket descriptor is not enough. On macOS the client already holds a
/// kernel-control socket before `connect`, and stopping the daemon then makes
/// the real connect fail with connection refused.
fn watcher_connected_to_daemon(pid: u32, socket: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        macos_connected_to_daemon(pid, socket)
    }
    #[cfg(not(target_os = "macos"))]
    {
        linux_connected_to_daemon(pid, socket)
    }
}

/// `St` `03` is a connected unix socket (`SS_CONNECTED` in `/proc/net/unix`).
/// `01` is unconnected, including a listener. A client socket has an empty
/// local path; a different named socket does not count.
fn unix_socket_is_connected(table: &str, inodes: &[u64], socket: &str) -> bool {
    table.lines().any(|line| {
        let Some((state, inode, path)) = parse_proc_net_unix(line) else {
            return false;
        };
        state == "03" && inodes.contains(&inode) && (path.is_empty() || path == socket)
    })
}

fn parse_proc_net_unix(line: &str) -> Option<(&str, u64, &str)> {
    let rest = line.split_once(':')?.1.trim_start();
    let mut fields = rest.split_whitespace();
    let _refcount = fields.next()?;
    let _protocol = fields.next()?;
    let _flags = fields.next()?;
    let _kind = fields.next()?;
    let state = fields.next()?;
    let inode = fields.next()?.parse().ok()?;
    let path = fields.next().unwrap_or("");
    Some((state, inode, path))
}

#[cfg(not(target_os = "macos"))]
fn linux_connected_to_daemon(pid: u32, socket: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
        return false;
    };
    let mut inodes = Vec::new();
    for entry in entries.flatten() {
        let Ok(link) = std::fs::read_link(entry.path()) else {
            continue;
        };
        let text = link.to_string_lossy();
        let Some(inner) = text.strip_prefix("socket:[") else {
            continue;
        };
        let Some(inner) = inner.strip_suffix(']') else {
            continue;
        };
        if let Ok(inode) = inner.parse() {
            inodes.push(inode);
        }
    }
    if inodes.is_empty() {
        return false;
    }
    let Ok(table) = std::fs::read_to_string("/proc/net/unix") else {
        return false;
    };
    unix_socket_is_connected(&table, &inodes, &socket.to_string_lossy())
}

#[cfg(target_os = "macos")]
fn macos_connected_to_daemon(pid: u32, socket: &Path) -> bool {
    // `socket_fdinfo` in `<sys/proc_info.h>`. The peer path lives in
    // `soi_proto.pri_un.unsi_caddr.sun_path`; the bound path is `unsi_addr`.
    const INFO_BYTES: usize = 792;
    const FAMILY_OFFSET: usize = 184;
    const STATE_OFFSET: usize = 192;
    const KIND_OFFSET: usize = 256;
    const ADDR_PATH_OFFSET: usize = 282;
    const PEER_PATH_OFFSET: usize = 537;
    const PATH_CAP: usize = 104;
    const PROC_PIDFDSOCKETINFO: libc::c_int = 3;
    const SOCKINFO_UN: i32 = 3;
    const SOI_S_ISCONNECTED: i16 = 0x0002;

    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    let needed =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
    if needed <= 0 {
        return false;
    }
    let entry_size = std::mem::size_of::<libc::proc_fdinfo>();
    let mut descriptors = vec![
        libc::proc_fdinfo {
            proc_fd: 0,
            proc_fdtype: 0,
        };
        needed as usize / entry_size
    ];
    let received = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDLISTFDS,
            0,
            descriptors.as_mut_ptr().cast(),
            (descriptors.len() * entry_size) as libc::c_int,
        )
    };
    if received <= 0 || received as usize > descriptors.len() * entry_size {
        return false;
    }
    let want = socket.to_string_lossy();
    descriptors[..received as usize / entry_size]
        .iter()
        .filter(|descriptor| descriptor.proc_fdtype == libc::PROX_FDTYPE_SOCKET as u32)
        .any(|descriptor| {
            let mut info = vec![0u8; INFO_BYTES];
            let wrote = unsafe {
                libc::proc_pidfdinfo(
                    pid,
                    descriptor.proc_fd,
                    PROC_PIDFDSOCKETINFO,
                    info.as_mut_ptr().cast(),
                    INFO_BYTES as libc::c_int,
                )
            };
            wrote as usize > PEER_PATH_OFFSET
                && read_i32(&info, FAMILY_OFFSET) == Some(libc::AF_UNIX)
                && read_i32(&info, KIND_OFFSET) == Some(SOCKINFO_UN)
                && read_i16(&info, STATE_OFFSET)
                    .is_some_and(|state| state & SOI_S_ISCONNECTED == SOI_S_ISCONNECTED)
                && [ADDR_PATH_OFFSET, PEER_PATH_OFFSET]
                    .into_iter()
                    .any(|offset| c_path_at(&info, offset, PATH_CAP) == want.as_ref())
        })
}

#[cfg(target_os = "macos")]
fn read_i32(bytes: &[u8], offset: usize) -> Option<i32> {
    let end = offset.checked_add(4)?;
    Some(i32::from_ne_bytes(bytes.get(offset..end)?.try_into().ok()?))
}

#[cfg(target_os = "macos")]
fn read_i16(bytes: &[u8], offset: usize) -> Option<i16> {
    let end = offset.checked_add(2)?;
    Some(i16::from_ne_bytes(bytes.get(offset..end)?.try_into().ok()?))
}

#[cfg(target_os = "macos")]
fn c_path_at(bytes: &[u8], offset: usize, cap: usize) -> &str {
    let Some(region) = bytes.get(offset..offset.saturating_add(cap).min(bytes.len())) else {
        return "";
    };
    let end = region
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(region.len());
    std::str::from_utf8(&region[..end]).unwrap_or("")
}

#[test]
fn unix_socket_table_ignores_a_socket_that_is_not_connected_to_the_daemon() {
    let table = "\
Num RefCount Protocol Flags Type St Inode Path
0000000000000000: 00000002 00000000 00010000 0001 01 111 /tmp/pmux.sock
0000000000000000: 00000002 00000000 00000000 0001 01 222
0000000000000000: 00000003 00000000 00000000 0001 03 333
0000000000000000: 00000003 00000000 00000000 0001 03 444 /tmp/other.sock
0000000000000000: 00000003 00000000 00000000 0001 03 555 /tmp/pmux.sock
";
    assert!(
        !unix_socket_is_connected(table, &[111], "/tmp/pmux.sock"),
        "a listening socket is not the connected client"
    );
    assert!(
        !unix_socket_is_connected(table, &[222], "/tmp/pmux.sock"),
        "an unconnected socket is not the mail connection"
    );
    assert!(
        unix_socket_is_connected(table, &[333], "/tmp/pmux.sock"),
        "a connected client socket has an empty local path"
    );
    assert!(
        !unix_socket_is_connected(table, &[444], "/tmp/pmux.sock"),
        "a different named socket is not this daemon"
    );
    assert!(
        unix_socket_is_connected(table, &[555], "/tmp/pmux.sock"),
        "a connected socket named this control path counts"
    );
}
