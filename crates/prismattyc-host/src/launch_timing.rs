// SPDX-License-Identifier: MIT
//! Opt-in launch timing for measurement drivers.
//!
//! With `PRISMATTYC_LAUNCH_TIMING=1`, the app prints one stderr line per
//! launch milestone:
//!
//! ```text
//! prismattyc-host: launch: {"phase":"main","window":null,"since_main_ms":0.0,"unix_ms":...}
//! ```
//!
//! Phases are `main` (process entry), `window_created` (the window exists
//! and is visible) and `first_frame` (its first presented frame), the last
//! two once per window, numbered from 1 in opening order. `unix_ms` lets a
//! driver measure from its own clock, such as from before it spawned the
//! process or asked for a new window. Nothing is printed by default.

use std::sync::OnceLock;
use std::time::Instant;

pub(super) const PREFIX: &str = "prismattyc-host: launch: ";

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("PRISMATTYC_LAUNCH_TIMING").is_some_and(|value| value == "1")
    })
}

static MAIN: OnceLock<Instant> = OnceLock::new();
static WINDOWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The next window's number, from 1 in opening order.
pub(super) fn next_window() -> u64 {
    WINDOWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
}

/// Record process entry. Call first in `main`.
pub(super) fn start() {
    let _ = MAIN.get_or_init(Instant::now);
    mark("main", None);
}

/// Print a milestone line when launch timing is on.
pub(super) fn mark(phase: &str, window: Option<u64>) {
    if !enabled() {
        return;
    }
    eprintln!("{}", line(phase, window, MAIN.get().map(Instant::elapsed)));
}

fn line(phase: &str, window: Option<u64>, since_main: Option<std::time::Duration>) -> String {
    format!(
        "{PREFIX}{}",
        serde_json::json!({
            "phase": phase,
            "window": window,
            "since_main_ms": since_main.map(|elapsed| elapsed.as_secs_f64() * 1000.0),
            "unix_ms": prismattyc_mux::host_render_status::unix_ms(),
        })
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_names_the_phase_window_and_both_clocks() {
        let text = line(
            "first_frame",
            Some(2),
            Some(std::time::Duration::from_millis(1500)),
        );
        let json: serde_json::Value =
            serde_json::from_str(text.strip_prefix(PREFIX).expect("prefix")).unwrap();
        assert_eq!(json["phase"], "first_frame");
        assert_eq!(json["window"], 2);
        assert_eq!(json["since_main_ms"], 1500.0);
        assert!(json["unix_ms"].as_u64().unwrap() > 1_700_000_000_000);
    }
}
