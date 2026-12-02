// SPDX-License-Identifier: MIT
//! Standard output for the `pmux` command line.
//!
//! A reader that stops early, as `pmux ls | head` or `pmux ls | grep -q`
//! does, closes the pipe under pmux. `println!` panics on that. Once `pmux`
//! calls [`stop_when_reader_goes`], its output instead ends the process the
//! way a broken pipe ends a command-line tool by default: quietly, by
//! `SIGPIPE` on Unix. The exit status still says pmux did not finish, which
//! matters when the command was in the middle of an update or an uninstall.
//!
//! `print!` and `println!` in this crate and in `pmux` come here. The server
//! and the app never call [`stop_when_reader_goes`], so for them a failed
//! print panics exactly as `println!` does. Only standard output is
//! affected: a broken connection to pmuxd is still an ordinary error.

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};

static STOP_WHEN_READER_GOES: AtomicBool = AtomicBool::new(false);

/// Make a closed standard output end this process quietly. `pmux` calls
/// this first thing; long-lived processes do not.
pub fn stop_when_reader_goes() {
    STOP_WHEN_READER_GOES.store(true, Ordering::Relaxed);
}

/// What `print!` and `println!` call.
pub fn print(args: std::fmt::Arguments<'_>) {
    if let Err(error) = io::stdout().lock().write_fmt(args) {
        if reader_gone(&error) {
            stop();
        }
        panic!("failed printing to stdout: {error}");
    }
}

/// A direct write to standard output: a closed pipe ends the process as
/// [`print`] does, and any other error is returned.
pub fn checked<T>(result: io::Result<T>) -> io::Result<T> {
    if let Err(error) = &result {
        if reader_gone(error) {
            stop();
        }
    }
    result
}

fn reader_gone(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::BrokenPipe && STOP_WHEN_READER_GOES.load(Ordering::Relaxed)
}

/// End as a command-line tool ends on a broken pipe by default.
fn stop() -> ! {
    #[cfg(unix)]
    // SAFETY: restoring the default disposition and raising the signal in
    // this process. The Rust runtime ignores SIGPIPE; the default ends the
    // process at once, with nothing printed.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        libc::raise(libc::SIGPIPE);
    }
    // Windows has no SIGPIPE, and on Unix the signal may be blocked: exit
    // with the status a shell reports for a SIGPIPE death.
    std::process::exit(128 + 13)
}
