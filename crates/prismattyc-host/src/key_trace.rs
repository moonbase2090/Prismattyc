// SPDX-License-Identifier: MIT
//! Opt-in per-keystroke latency trace for the windowed host.
//!
//! Set `PRISMATTYC_KEY_TRACE=1` and each typed key prints one line that splits
//! the time from the key event to the committed frame into stages. Off by
//! default, the hooks are a single atomic-free flag read on the main thread.

use std::cell::Cell;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// Instants of the stages one outstanding keystroke has passed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Stamps {
    pub(crate) input: Option<Instant>,
    pub(crate) written: Option<Instant>,
    pub(crate) echoed: Option<Instant>,
    pub(crate) frame: Option<Instant>,
}

/// Timings the frame already measured, printed beside the stage split.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Parts {
    pub(crate) raster_us: u64,
    pub(crate) present_us: u64,
    pub(crate) write_us: u64,
    pub(crate) commit_us: u64,
    pub(crate) dirty_tiles: usize,
    pub(crate) changed_tiles: usize,
}

/// Stage durations in microseconds for one finished keystroke.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stages {
    pub(crate) input_to_write_us: u64,
    pub(crate) write_to_echo_us: u64,
    pub(crate) echo_to_frame_us: u64,
    pub(crate) frame_to_commit_us: u64,
    pub(crate) total_us: u64,
}

fn us(from: Instant, to: Instant) -> u64 {
    u64::try_from(to.saturating_duration_since(from).as_micros()).unwrap_or(u64::MAX)
}

impl Stamps {
    /// Stage durations once every stage was seen; `None` while one is missing.
    pub(crate) fn stages(self, committed: Instant) -> Option<Stages> {
        let (input, written, echoed, frame) =
            (self.input?, self.written?, self.echoed?, self.frame?);
        Some(Stages {
            input_to_write_us: us(input, written),
            write_to_echo_us: us(written, echoed),
            echo_to_frame_us: us(echoed, frame),
            frame_to_commit_us: us(frame, committed),
            total_us: us(input, committed),
        })
    }
}

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::env_flag_enabled("PRISMATTYC_KEY_TRACE"))
}

thread_local! {
    static AWAITING_VISIBLE: Cell<Option<(Instant, Instant)>> = const { Cell::new(None) };
    static OUTSTANDING: Cell<Stamps> = const { Cell::new(Stamps { input: None, written: None, echoed: None, frame: None }) };
}

fn update(f: impl FnOnce(&mut Stamps)) {
    OUTSTANDING.with(|cell| {
        let mut stamps = cell.get();
        f(&mut stamps);
        cell.set(stamps);
    });
}

/// A key press reached the host. Starts a fresh trace.
pub(crate) fn input() {
    if enabled() {
        OUTSTANDING.with(|cell| {
            cell.set(Stamps {
                input: Some(Instant::now()),
                ..Stamps::default()
            });
        });
    }
}

/// The key's bytes were handed to the child writer.
pub(crate) fn written() {
    if enabled() {
        update(|s| {
            if s.input.is_some() && s.written.is_none() {
                s.written = Some(Instant::now());
            }
        });
    }
}

/// The first output the child produced after the write was drained.
pub(crate) fn echoed() {
    if enabled() {
        update(|s| {
            if s.written.is_some() && s.echoed.is_none() {
                s.echoed = Some(Instant::now());
            }
        });
    }
}

/// The host began the frame that will carry the echo.
pub(crate) fn frame_started() {
    if enabled() {
        update(|s| {
            if s.echoed.is_some() && s.frame.is_none() {
                s.frame = Some(Instant::now());
            }
        });
    }
}

/// The first screen refresh after the committed frame. Prints the visible line.
#[cfg(target_os = "macos")]
pub(crate) fn visible(at: Instant) {
    if let Some((input, committed)) = AWAITING_VISIBLE.with(Cell::take) {
        eprintln!(
            "prismattyc-host: key-visible commit_to_visible_us={} input_to_visible_us={}",
            us(committed, at),
            us(input, at)
        );
    }
}

/// The frame was committed to the window. Prints the line and resets.
/// Returns true when a traced key now waits for its visible refresh.
pub(crate) fn committed(parts: Parts) -> bool {
    if !enabled() {
        return false;
    }
    let done = Instant::now();
    let stamps = OUTSTANDING.with(Cell::take);
    if let Some(stages) = stamps.stages(done) {
        eprintln!(
            "prismattyc-host: key-trace input_to_write_us={} write_to_echo_us={} echo_to_frame_us={} frame_to_commit_us={} raster_us={} present_us={} write_us={} commit_us={} dirty_tiles={} changed_tiles={} total_us={}",
            stages.input_to_write_us,
            stages.write_to_echo_us,
            stages.echo_to_frame_us,
            stages.frame_to_commit_us,
            parts.raster_us,
            parts.present_us,
            parts.write_us,
            parts.commit_us,
            parts.dirty_tiles,
            parts.changed_tiles,
            stages.total_us
        );
        AWAITING_VISIBLE.with(|cell| cell.set(stamps.input.map(|input| (input, done))));
        return true;
    }
    false
}

/// Wait that a 60 Hz and a 120 Hz frame add on average, for the report.
#[allow(dead_code)]
pub(crate) const fn mean_frame_wait(hz: u32) -> Duration {
    Duration::from_micros(500_000 / hz as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stages_split_the_total_and_need_every_stamp() {
        let base = Instant::now();
        let at = |us: u64| base + Duration::from_micros(us);
        let stamps = Stamps {
            input: Some(at(0)),
            written: Some(at(100)),
            echoed: Some(at(300)),
            frame: Some(at(8_600)),
        };
        let stages = stamps.stages(at(9_000)).expect("complete");
        assert_eq!(stages.input_to_write_us, 100);
        assert_eq!(stages.write_to_echo_us, 200);
        assert_eq!(stages.echo_to_frame_us, 8_300);
        assert_eq!(stages.frame_to_commit_us, 400);
        assert_eq!(stages.total_us, 9_000);
        let partial = Stamps {
            frame: None,
            ..stamps
        };
        assert_eq!(partial.stages(at(9_000)), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn visible_prints_once_and_only_after_a_commit_armed_it() {
        let now = Instant::now();
        visible(now);
        assert_eq!(AWAITING_VISIBLE.with(Cell::get), None);
        AWAITING_VISIBLE.with(|cell| cell.set(Some((now, now))));
        visible(now + Duration::from_micros(4_000));
        assert_eq!(AWAITING_VISIBLE.with(Cell::get), None);
    }
}
