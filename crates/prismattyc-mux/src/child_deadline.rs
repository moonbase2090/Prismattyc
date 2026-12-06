//! Run a child process for at most a given time, then stop it and everything
//! it started.
//!
//! Update probes (`pmux update --check`, `pmux versions`,
//! `pmux restart --plan`) run as child processes, and some of them start
//! their own children (the update check runs a network transfer). Without a
//! deadline a hung probe hangs the update and the dialog that is waiting for
//! it. Each of them runs through this module. A probe still running at its
//! deadline is stopped with its whole process tree, and the wait fails with
//! [`std::io::ErrorKind::TimedOut`].
//!
//! The tree is the probe's own process group on unix and a private job on
//! Windows. A daemon the probe starts leaves the group (it calls `setsid`);
//! on Windows the job allows breakaway, so a pane holder, which asks for it,
//! leaves the job too. The tree is stopped only at the deadline: a probe
//! that finishes in time leaves anything it started running.

use std::io::{self, Read};
use std::process::{Child, Command, ExitStatus, Output};
use std::time::{Duration, Instant};

/// How often a waiting caller checks the child.
const POLL: Duration = Duration::from_millis(10);

/// A child started by [`spawn`], with the handle that stops its tree.
pub struct Running {
    child: Child,
    #[cfg(windows)]
    job: crate::platform::ProbeJob,
}

impl Running {
    /// The child process itself, for its standard streams.
    pub fn child(&mut self) -> &mut Child {
        &mut self.child
    }

    /// Stop the child and every process still in its tree, then reap it.
    fn stop_tree(&mut self) {
        #[cfg(unix)]
        // SAFETY: the child leads its own process group (see `spawn`), which
        // holds only this probe and what it started.
        unsafe {
            libc::kill(-(self.child.id() as libc::pid_t), libc::SIGKILL);
        }
        #[cfg(windows)]
        self.job.terminate();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Start `command` in its own process group (unix) or a private job
/// (Windows), so [`wait`] can stop everything it starts.
pub fn spawn(command: &mut Command) -> io::Result<Running> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
        Ok(Running {
            child: prismattyc_process::spawn(command)?,
        })
    }
    #[cfg(windows)]
    {
        let (child, job) = crate::platform::spawn_in_job(
            command,
            windows_sys::Win32::System::JobObjects::JOB_OBJECT_LIMIT_BREAKAWAY_OK,
        )?;
        Ok(Running { child, job })
    }
    #[cfg(not(any(unix, windows)))]
    {
        Ok(Running {
            child: prismattyc_process::spawn(command)?,
        })
    }
}

/// Wait for `running` until `limit` has passed, then stop it and its tree.
/// `what` names the command in the error.
pub fn wait(running: &mut Running, limit: Duration, what: &str) -> io::Result<ExitStatus> {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = running.child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            running.stop_tree();
            return Err(timed_out(what, limit));
        }
        std::thread::sleep(POLL);
    }
}

/// Spawn `command` with its stdout and stderr piped and collect both, as
/// `Child::wait_with_output` does, stopping its tree at `limit`. After a
/// timeout the readers are left behind rather than joined: a process that
/// left the tree may still hold the pipes open.
pub fn output(command: &mut Command, limit: Duration, what: &str) -> io::Result<Output> {
    command
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut running = spawn(command)?;
    let stdout = running.child.stdout.take().map(reader);
    let stderr = running.child.stderr.take().map(reader);
    let status = wait(&mut running, limit, what)?;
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
        let mut running = spawn(&mut shell("sleep 30")).unwrap();
        let error = wait(&mut running, Duration::from_millis(200), "the probe").unwrap_err();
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
        // Stopped and reaped: its exit status is already known.
        assert!(running.child().try_wait().unwrap().is_some());
    }

    #[test]
    fn a_timed_out_probe_leaves_no_running_descendant() {
        // The probe starts a long transfer of its own, as the update check
        // does, then hangs. Both hold the write end of a pipe, so its end of
        // file arrives only once neither is running.
        let (mut reader, writer) = std::io::pipe().unwrap();
        let mut command = shell("sleep 30 & sleep 30");
        command.stdout(writer);
        let started = Instant::now();
        let mut running = spawn(&mut command).unwrap();
        drop(command);
        let error = wait(&mut running, Duration::from_millis(500), "the probe").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        let mut rest = Vec::new();
        reader.read_to_end(&mut rest).unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "a child of the probe outlived it: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_probe_that_finishes_in_time_leaves_what_it_started() {
        // A daemon a probe starts in time is not the probe's to stop.
        let output = output(
            &mut shell("sleep 30 < /dev/null > /dev/null 2>&1 & echo $!"),
            Duration::from_secs(10),
            "the probe",
        )
        .unwrap();
        assert!(output.status.success());
        let daemon: libc::pid_t = String::from_utf8(output.stdout)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // SAFETY: signal 0 only checks that the pid exists.
        let alive = unsafe { libc::kill(daemon, 0) } == 0;
        // SAFETY: ends the test's own background sleep.
        unsafe {
            libc::kill(daemon, libc::SIGKILL);
        }
        assert!(alive, "{daemon} was stopped although the probe finished");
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
}
