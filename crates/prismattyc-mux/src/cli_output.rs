// SPDX-License-Identifier: MIT
//! Standard output for the `pmux` command line.
//!
//! A reader that stops early, as `pmux ls | head` or `pmux ls | grep -q`
//! does, closes the pipe under pmux. `println!` panics on that. Once `pmux`
//! calls [`stop_when_reader_goes`], its output instead ends the process
//! quietly, in one of two ways ([`ReaderGone`]): with success for a command
//! that only reads, since whoever stopped reading has what they wanted, or
//! by `SIGPIPE`, as other command-line tools end, for a command that may
//! change something and so may not have finished.
//!
//! `print!` and `println!` in this crate and in `pmux` come here. The server
//! and the app never call [`stop_when_reader_goes`], so for them a failed
//! print panics exactly as `println!` does. Only standard output is
//! affected: a broken connection to pmuxd is still an ordinary error.

use std::io::{self, Write};
use std::sync::atomic::{AtomicU8, Ordering};

/// How a closed standard output ends pmux.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReaderGone {
    /// Exit with success: the command only reads.
    Succeed,
    /// End by `SIGPIPE`: the command may change something and may not have
    /// finished, so the status must not say it did.
    Signal,
}

const OFF: u8 = 0;
const SUCCEED: u8 = 1;
const SIGNAL: u8 = 2;
static WHEN_READER_GOES: AtomicU8 = AtomicU8::new(OFF);

/// Make a closed standard output end this process quietly, as `how` says.
/// `pmux` calls this; long-lived processes do not.
pub fn stop_when_reader_goes(how: ReaderGone) {
    let mode = match how {
        ReaderGone::Succeed => SUCCEED,
        ReaderGone::Signal => SIGNAL,
    };
    WHEN_READER_GOES.store(mode, Ordering::Relaxed);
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
    error.kind() == io::ErrorKind::BrokenPipe && WHEN_READER_GOES.load(Ordering::Relaxed) != OFF
}

fn stop() -> ! {
    if WHEN_READER_GOES.load(Ordering::Relaxed) == SUCCEED {
        std::process::exit(0);
    }
    // End as a command-line tool ends on a broken pipe by default.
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
