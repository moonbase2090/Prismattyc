//! Wait for a child process for at most a given time.
//!
//! Update probes (`pmux update --check`, `pmux versions`,
//! `pmux restart --plan`) run as child processes. Without a deadline a hung
//! probe hangs the update and the dialog that is waiting for it. Each of them
//! waits through this module; a child still running at its deadline is killed
//! and the wait fails with [`std::io::ErrorKind::TimedOut`].

use std::io::{self, Read};
use std::process::{Child, Command, ExitStatus, Output};
use std::time::{Duration, Instant};

/// How often a waiting caller checks the child.
const POLL: Duration = Duration::from_millis(10);

/// Wait for `child` until `limit` has passed, then kill it. `what` names the
/// command in the error.
pub fn wait(child: &mut Child, limit: Duration, what: &str) -> io::Result<ExitStatus> {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(timed_out(what, limit));
        }
        std::thread::sleep(POLL);
    }
}

/// Spawn `command` with its stdout and stderr piped and collect both, as
/// `Child::wait_with_output` does, killing the child at `limit`. After a
/// timeout the readers are left behind rather than joined: a process the
/// child started may still hold the pipes open.
pub fn output(command: &mut Command, limit: Duration, what: &str) -> io::Result<Output> {
    command
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = prismattyc_process::spawn(command)?;
    let stdout = child.stdout.take().map(reader);
    let stderr = child.stderr.take().map(reader);
    let status = wait(&mut child, limit, what)?;
    let collect = |handle: Option<std::thread::JoinHandle<Vec<u8>>>| {
        handle
            .and_then(|handle| handle.join().ok())
            .unwrap_or_default()
    };
    Ok(Output {
        status,
        stdout: collect(stdout),
        stderr: collect(stderr),
    })
}

fn reader(mut stream: impl Read + Send + 'static) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stream.read_to_end(&mut bytes);
        bytes
    })
}

fn timed_out(what: &str, limit: Duration) -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        format!(
            "{what} did not finish in {} s and was stopped",
            limit.as_secs_f32()
        ),
    )
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn shell(script: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        command
    }

    #[test]
    fn a_hung_child_is_stopped_at_its_deadline() {
        let started = Instant::now();
        let mut child = prismattyc_process::spawn(&mut shell("sleep 30")).unwrap();
        let pid = child.id();
        let error = wait(&mut child, Duration::from_millis(200), "the probe").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(
            error.to_string().starts_with("the probe did not finish"),
            "{error}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        // The child was reaped, so its pid no longer names a live process.
        // SAFETY: signal 0 only checks that the pid exists.
        assert_eq!(unsafe { libc::kill(pid as libc::pid_t, 0) }, -1);
    }

    #[test]
    fn a_child_that_finishes_in_time_keeps_its_status_and_output() {
        let output = output(
            &mut shell("echo out; echo err >&2; exit 3"),
            Duration::from_secs(10),
            "the probe",
        )
        .unwrap();
        assert_eq!(output.status.code(), Some(3));
        assert_eq!(output.stdout, b"out\n");
        assert_eq!(output.stderr, b"err\n");
    }

    #[test]
    fn output_returns_at_the_deadline_even_when_a_grandchild_holds_the_pipe() {
        let started = Instant::now();
        // The background sleep keeps stdout open after the shell is killed.
        let error = output(
            &mut shell("sleep 4 & sleep 30"),
            Duration::from_millis(200),
            "the probe",
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
    }
}
