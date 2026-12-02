//! A reader that closes pmux's output early, as `pmux ls | head` or
//! `pmux ls | grep -q` does, ends pmux quietly instead of a panic or an
//! error message: with success for a command that only reads, by SIGPIPE
//! for one that changes something.
#![cfg(unix)]

mod support;

use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

struct Home {
    root: PathBuf,
}

impl Home {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("pcs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["home", "run", "data", "state", "config"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(root.join("run"), std::fs::Permissions::from_mode(0o700)).unwrap();
        Self { root }
    }

    fn pmux(&self, args: &[&str]) -> Command {
        let mut command = prismattyc_process::capture_command(env!("CARGO_BIN_EXE_pmux"));
        support::clear_command_env(&mut command);
        command
            .env("HOME", self.root.join("home"))
            .env("XDG_RUNTIME_DIR", self.root.join("run"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .stdin(Stdio::null())
            .args(args);
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        let output = prismattyc_process::spawn(&mut self.pmux(args))
            .and_then(std::process::Child::wait_with_output)
            .expect("run pmux");
        assert!(
            output.status.success(),
            "pmux {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output
    }

    /// Runs pmux with its output going to a pipe nobody reads any more.
    fn run_into_closed_pipe(&self, args: &[&str]) -> Output {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let mut command = self.pmux(args);
        command.stdout(writer).stderr(Stdio::piped());
        prismattyc_process::spawn(&mut command)
            .and_then(std::process::Child::wait_with_output)
            .expect("run pmux")
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = prismattyc_process::spawn(&mut self.pmux(&["stop"]))
            .and_then(std::process::Child::wait_with_output);
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn a_reader_that_closes_early_ends_pmux_quietly() {
    let home = Home::new();
    home.run(&["up"]);
    // Commands that only read end with success. Help text and the session
    // list come from pmux itself; the pane's screen through a direct write;
    // the plug-in list and the update help from library code the CLI calls.
    let reads: [&[&str]; 5] = [
        &["--help"],
        &["ls"],
        &["save-buffer", "default", "-"],
        &["plugin", "list"],
        &["update", "--help"],
    ];
    for args in reads {
        let read = home.run(args);
        assert!(!read.stdout.is_empty(), "pmux {args:?} printed nothing");

        let unread = home.run_into_closed_pipe(args);
        assert!(
            unread.status.success() && unread.stderr.is_empty(),
            "pmux {args:?} into a closed pipe: {:?}, stderr {:?}",
            unread.status,
            String::from_utf8_lossy(&unread.stderr)
        );
    }

    // A command that changes something ends by SIGPIPE, so its status does
    // not claim it finished. What it did before printing stays done.
    let unread = home.run_into_closed_pipe(&["new", "--no-attach", "unread"]);
    assert!(
        unread.status.signal() == Some(libc::SIGPIPE) && unread.stderr.is_empty(),
        "pmux new into a closed pipe: {:?}, stderr {:?}",
        unread.status,
        String::from_utf8_lossy(&unread.stderr)
    );
    let sessions = String::from_utf8(home.run(&["ls"]).stdout).unwrap();
    assert!(sessions.contains("session unread "), "{sessions}");

    // Help printed before a usage error keeps the failure status.
    for args in [&[][..], &["no-such-command"]] {
        let unread = home.run_into_closed_pipe(args);
        assert!(
            !unread.status.success(),
            "pmux {args:?} into a closed pipe: {:?}",
            unread.status
        );
    }
}
