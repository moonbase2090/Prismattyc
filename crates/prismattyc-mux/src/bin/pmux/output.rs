// SPDX-License-Identifier: MIT
//! pmux's own standard output.
//!
//! A reader that stops early, as `pmux ls | head` or `pmux ls | grep -q`
//! does, closes the pipe under pmux. `println!` panics on that; pmux instead
//! stops quietly with success, since whoever asked has what they wanted.
//! Only standard output is treated this way: a broken connection to pmuxd
//! is still an error.

use std::io::{self, Write};

/// What `print!` and `println!` call in this binary.
pub(crate) fn print(args: std::fmt::Arguments<'_>) {
    if let Err(error) = io::stdout().lock().write_fmt(args) {
        if reader_gone(&error) {
            stop();
        }
        panic!("failed printing to stdout: {error}");
    }
}

/// A direct write to standard output: a reader that went away stops pmux
/// quietly, and any other error is returned.
pub(crate) fn checked<T>(result: io::Result<T>) -> io::Result<T> {
    if let Err(error) = &result {
        if reader_gone(error) {
            stop();
        }
    }
    result
}

fn reader_gone(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::BrokenPipe
}

fn stop() -> ! {
    std::process::exit(0)
}
