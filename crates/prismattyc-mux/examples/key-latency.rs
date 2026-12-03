//! Keystroke latency of the session server, plus a CPU paint of the echo.
//!
//! The server half writes one byte into a private pane and waits until that
//! byte is delivered on the pane output stream. The paint half feeds the same
//! bytes into a terminal grid and fills only the cells that grid marks dirty.
//! Neither half needs a GPU or a window.
//!
//! ```text
//! cargo run --release -p prismattyc-mux --example key-latency
//! ```

#[cfg(unix)]
use std::collections::BTreeMap;
#[cfg(unix)]
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::path::PathBuf;
#[cfg(unix)]
use std::time::{Duration, Instant};

#[cfg(unix)]
use prismattyc_emulator::Emulator;
#[cfg(unix)]
use prismattyc_mux::{
    ControlPlane, ControlRequest, ControlResponse, ControlResponseBody, ControlResponseData,
    ControlServer, Domain, PaneEvent, SpawnSpec, WindowBounds, PROTOCOL_VERSION,
};

#[cfg(unix)]
const SAMPLES: usize = 80;
#[cfg(unix)]
const COLS: usize = 80;
#[cfg(unix)]
const ROWS: usize = 24;
/// The old drain slept 4 ms per wake, so a median under 2 ms means that sleep
/// is gone. Shutdown used the same sleep and sat at about 4 ms.
#[cfg(unix)]
const SERVER_P50_BUDGET_US: u64 = 2_000;
#[cfg(unix)]
const SHUTDOWN_BUDGET_US: u64 = 2_000;

#[cfg(not(unix))]
fn main() {
    println!("key-latency measures a private session socket on unix");
}

#[cfg(unix)]
fn main() {
    unix_main();
}

#[cfg(unix)]
fn unix_main() {
    let socket = std::env::temp_dir().join(format!(
        "prismattyc-key-latency-{}.sock",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&socket);
    let (plane, pane) = live_plane(&socket);
    let server = ControlServer::bind(&socket, plane).expect("bind");
    let mut writer = connect(&socket);
    let mut reader = connect(&socket);
    let mut writer_ids = 1u64;
    let mut reader_ids = 1u64;
    let writer_id = register(&mut writer, &mut writer_ids);
    let reader_id = register(&mut reader, &mut reader_ids);
    acquire(&mut writer, &mut writer_ids, writer_id, pane);
    let mut from_seq = catch_up(&mut reader, &mut reader_ids, reader_id, pane);
    subscribe(&mut reader, &mut reader_ids, reader_id, pane, from_seq);
    // Warm the echo path once so the first sample is not the shell's startup.
    write_byte(&mut writer, &mut writer_ids, writer_id, pane, b'W');
    let _ = read_until_byte(&mut reader, &mut from_seq, b'W', Duration::from_secs(3));

    let idle_cpu = sample_cpu(Duration::from_millis(400));
    let mut server_us = Vec::with_capacity(SAMPLES);
    let mut paint_us = Vec::with_capacity(SAMPLES);
    let mut end_to_end_us = Vec::with_capacity(SAMPLES);
    let typing_started = Instant::now();
    let typing_cpu_before = process_cpu_secs();
    let mut screen = Emulator::new(COLS, ROWS, 100);
    let mut frame = vec![0u32; COLS * ROWS * 8 * 16];
    for index in 0..SAMPLES {
        let byte = b"abcdefghijklmnopqrstuvwxyz"[index % 26];
        let started = Instant::now();
        write_byte(&mut writer, &mut writer_ids, writer_id, pane, byte);
        let echoed = read_until_byte(&mut reader, &mut from_seq, byte, Duration::from_secs(3));
        let server_done = started.elapsed();
        let paint_started = Instant::now();
        paint_echo(&mut screen, &mut frame, &echoed);
        let painted = paint_started.elapsed();
        server_us.push(micros(server_done));
        paint_us.push(micros(painted));
        end_to_end_us.push(micros(server_done.saturating_add(painted)));
    }
    let typing_cpu = process_cpu_secs() - typing_cpu_before;
    let typing_wall = typing_started.elapsed();
    let typing_wall_secs = typing_wall.as_secs_f64().max(0.001);
    drop(writer);
    drop(reader);
    let shutdown_started = Instant::now();
    drop(server);
    let shutdown = shutdown_started.elapsed();
    let _ = std::fs::remove_file(&socket);

    server_us.sort_unstable();
    paint_us.sort_unstable();
    end_to_end_us.sort_unstable();
    let server_p50 = percentile(&server_us, 50);
    let shutdown_us = micros(shutdown);
    println!(
        "samples={SAMPLES} server_p50_us={server_p50} server_p95_us={} server_p99_us={} paint_p50_us={} paint_p95_us={} paint_p99_us={} key_to_paint_p50_us={} key_to_paint_p95_us={} key_to_paint_p99_us={} idle_cpu_percent={:.2} typing_cpu_percent={:.2} typing_wall_us={} typing_cpu_us={} shutdown_us={shutdown_us}",
        percentile(&server_us, 95),
        percentile(&server_us, 99),
        percentile(&paint_us, 50),
        percentile(&paint_us, 95),
        percentile(&paint_us, 99),
        percentile(&end_to_end_us, 50),
        percentile(&end_to_end_us, 95),
        percentile(&end_to_end_us, 99),
        idle_cpu,
        typing_cpu / typing_wall_secs * 100.0,
        micros(typing_wall),
        (typing_cpu * 1_000_000.0).round() as u64,
    );
    if server_p50 > SERVER_P50_BUDGET_US || shutdown_us > SHUTDOWN_BUDGET_US || idle_cpu > 15.0 {
        eprintln!(
            "key-latency over budget: server p50 {server_p50} us (limit {SERVER_P50_BUDGET_US}), shutdown {shutdown_us} us (limit {SHUTDOWN_BUDGET_US}), idle {idle_cpu:.2}%"
        );
        std::process::exit(1);
    }
}

#[cfg(unix)]
fn live_plane(socket: &std::path::Path) -> (ControlPlane, u64) {
    let domain = Domain::bootstrap("latency").expect("domain");
    let session = domain.sessions().next().expect("session");
    let window = session.windows[0];
    let pane = domain.window(window).expect("window").layout.panes()[0];
    let plane = ControlPlane::new_live(
        domain,
        [WindowBounds {
            window_id: window.get(),
            cols: COLS as u32,
            rows: ROWS as u32,
        }],
        Some(64),
        [(pane.get(), echo_spawn())],
        Some(socket.to_path_buf()),
    )
    .expect("live plane");
    (plane, pane.get())
}

#[cfg(unix)]
fn echo_spawn() -> SpawnSpec {
    SpawnSpec {
        program: "/bin/sh".into(),
        argv: vec!["-c".into(), "exec stdbuf -o0 cat".into()],
        cwd: Some(PathBuf::from("/tmp")),
        env: BTreeMap::from([("TERM".into(), "dumb".into())]),
    }
}

#[cfg(unix)]
struct Conn {
    reader: BufReader<std::os::unix::net::UnixStream>,
}

#[cfg(unix)]
fn connect(socket: &std::path::Path) -> Conn {
    let stream = std::os::unix::net::UnixStream::connect(socket).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("timeout");
    Conn {
        reader: BufReader::new(stream),
    }
}

#[cfg(unix)]
impl Conn {
    fn send(&mut self, request: &ControlRequest) {
        serde_json::to_writer(self.reader.get_mut(), request).expect("encode");
        self.reader.get_mut().write_all(b"\n").expect("newline");
        self.reader.get_mut().flush().expect("flush");
    }

    fn recv(&mut self) -> ControlResponse {
        let mut line = String::new();
        self.reader.read_line(&mut line).expect("read");
        serde_json::from_str(&line).unwrap_or_else(|error| panic!("decode {error}: {line}"))
    }

    fn round_trip(&mut self, request: &ControlRequest) -> ControlResponse {
        self.send(request);
        self.recv()
    }
}

#[cfg(unix)]
fn next_id(ids: &mut u64) -> u64 {
    let id = *ids;
    *ids += 1;
    id
}

#[cfg(unix)]
fn register(stream: &mut Conn, ids: &mut u64) -> u64 {
    let response = stream.round_trip(&ControlRequest::RegisterClient {
        version: PROTOCOL_VERSION,
        request_id: next_id(ids),
    });
    match response.body {
        ControlResponseBody::Ok {
            response: ControlResponseData::ClientRegistered { client_id },
        } => client_id,
        other => panic!("register: {other:?}"),
    }
}

#[cfg(unix)]
fn acquire(stream: &mut Conn, ids: &mut u64, client: u64, pane: u64) {
    let response = stream.round_trip(&ControlRequest::AcquireLease {
        version: PROTOCOL_VERSION,
        request_id: next_id(ids),
        client_id: client,
        pane_id: pane,
    });
    assert!(
        matches!(response.body, ControlResponseBody::Ok { .. }),
        "lease: {:?}",
        response.body
    );
}

#[cfg(unix)]
fn catch_up(stream: &mut Conn, ids: &mut u64, client: u64, pane: u64) -> u64 {
    let response = stream.round_trip(&ControlRequest::SubscribePane {
        version: PROTOCOL_VERSION,
        request_id: next_id(ids),
        client_id: client,
        pane_id: pane,
        from_seq: 0,
        timeout_ms: 0,
    });
    match response.body {
        ControlResponseBody::Ok {
            response: ControlResponseData::PaneSubscribe { through_seq, .. },
        } => through_seq,
        other => panic!("catch-up: {other:?}"),
    }
}

#[cfg(unix)]
fn subscribe(stream: &mut Conn, ids: &mut u64, client: u64, pane: u64, from_seq: u64) {
    stream.send(&ControlRequest::SubscribePane {
        version: PROTOCOL_VERSION,
        request_id: next_id(ids),
        client_id: client,
        pane_id: pane,
        from_seq,
        timeout_ms: 60_000,
    });
}

#[cfg(unix)]
fn write_byte(stream: &mut Conn, ids: &mut u64, client: u64, pane: u64, byte: u8) {
    let response = stream.round_trip(&ControlRequest::WritePane {
        version: PROTOCOL_VERSION,
        request_id: next_id(ids),
        client_id: client,
        pane_id: pane,
        data: (byte as char).to_string(),
    });
    assert!(
        matches!(response.body, ControlResponseBody::Ok { .. }),
        "write: {:?}",
        response.body
    );
}

#[cfg(unix)]
fn read_until_byte(stream: &mut Conn, from_seq: &mut u64, byte: u8, budget: Duration) -> Vec<u8> {
    let deadline = Instant::now() + budget;
    let mut got = Vec::new();
    while Instant::now() < deadline {
        let response = stream.recv();
        if let ControlResponseBody::Ok {
            response:
                ControlResponseData::PaneSubscribe {
                    events,
                    through_seq,
                    ..
                },
        } = response.body
        {
            *from_seq = through_seq;
            for frame in events {
                if let PaneEvent::Output { bytes } = frame.event {
                    got.extend(bytes);
                }
            }
            if got.contains(&byte) {
                return got;
            }
        }
    }
    panic!("echo of {:?} did not arrive, got {got:?}", byte as char);
}

#[cfg(unix)]
fn paint_echo(screen: &mut Emulator, frame: &mut [u32], echoed: &[u8]) {
    let _ = screen.feed(echoed);
    let damage = screen.take_damage();
    let cols = screen.screen().columns();
    for row in damage.dirty_rows() {
        for col in 0..cols {
            if !damage.is_cell_dirty(row, col) {
                continue;
            }
            let cell = screen.screen().view_cell(0, row, col);
            let pixel = u32::from(cell.character as u8);
            let origin = (row * 16) * (cols * 8) + col * 8;
            for y in 0..16 {
                let start = origin + y * cols * 8;
                if start + 8 <= frame.len() {
                    frame[start..start + 8].fill(pixel);
                }
            }
        }
    }
}

#[cfg(unix)]
fn percentile(sorted: &[u64], percentile: u64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let index = ((sorted.len() - 1) as u64 * percentile / 100) as usize;
    sorted[index]
}

#[cfg(unix)]
fn micros(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

#[cfg(unix)]
fn sample_cpu(interval: Duration) -> f64 {
    let before = process_cpu_secs();
    let wall = Instant::now();
    std::thread::sleep(interval);
    let cpu = process_cpu_secs() - before;
    cpu / wall.elapsed().as_secs_f64().max(0.001) * 100.0
}

#[cfg(unix)]
fn process_cpu_secs() -> f64 {
    #[cfg(target_os = "linux")]
    {
        let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
        let Some((_, rest)) = stat.rsplit_once(')') else {
            return 0.0;
        };
        let fields: Vec<&str> = rest.split_whitespace().collect();
        let utime: u64 = fields
            .get(11)
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        let stime: u64 = fields
            .get(12)
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        (utime + stime) as f64 / 100.0
    }
    #[cfg(not(target_os = "linux"))]
    {
        0.0
    }
}
