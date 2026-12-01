// SPDX-License-Identifier: MIT
//! Caps how often the host paints to the display's refresh interval.
//!
//! A frame that follows idle time paints at once, so a typed key does not wait
//! for a frame boundary, even when an animation frame was painted a moment
//! before it. Only a burst is held back: once the last two paints were less
//! than two refresh intervals apart, the next waits one interval after the last. A flood of output then produces about one frame per refresh instead
//! of as many as the CPU allows, and each frame carries everything that
//! arrived meanwhile.

use std::time::{Duration, Instant};

/// Interval used when the display does not report a refresh rate.
const FALLBACK_HZ: u32 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FramePacer {
    interval: Duration,
    last_paint: Option<Instant>,
    /// Whether the last paint came within two intervals of the one before it,
    /// which a throttled burst does (it paints one interval apart).
    bursting: bool,
}

impl Default for FramePacer {
    fn default() -> Self {
        Self::new(None)
    }
}

impl FramePacer {
    /// `millihertz` is the display's refresh rate as winit reports it.
    pub(crate) fn new(millihertz: Option<u32>) -> Self {
        Self {
            interval: interval_for(millihertz),
            last_paint: None,
            bursting: false,
        }
    }

    pub(crate) fn set_refresh(&mut self, millihertz: Option<u32>) {
        self.interval = interval_for(millihertz);
    }

    #[cfg(test)]
    pub(crate) fn interval(&self) -> Duration {
        self.interval
    }

    /// When a frame wanted at `now` may be painted, or `None` to paint now.
    pub(crate) fn defer_until(&self, now: Instant) -> Option<Instant> {
        if !self.bursting {
            return None;
        }
        let due = self.last_paint? + self.interval;
        (due > now).then_some(due)
    }

    pub(crate) fn painted(&mut self, at: Instant) {
        self.bursting = self
            .last_paint
            .is_some_and(|last| at.saturating_duration_since(last) < self.interval * 2);
        self.last_paint = Some(at);
    }
}

fn interval_for(millihertz: Option<u32>) -> Duration {
    let millihertz = millihertz
        .filter(|&mhz| mhz >= 1_000)
        .unwrap_or(FALLBACK_HZ * 1_000);
    Duration::from_nanos(1_000_000_000_000 / u64::from(millihertz))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_interval_follows_the_reported_rate_and_falls_back_to_sixty() {
        assert_eq!(FramePacer::new(Some(120_000)).interval().as_micros(), 8_333);
        assert_eq!(FramePacer::new(Some(60_000)).interval().as_micros(), 16_666);
        assert_eq!(FramePacer::new(None).interval().as_micros(), 16_666);
        assert_eq!(FramePacer::new(Some(0)).interval().as_micros(), 16_666);
    }

    #[test]
    fn the_first_frame_and_one_after_idle_paint_at_once() {
        let start = Instant::now();
        let mut pacer = FramePacer::new(Some(120_000));
        assert_eq!(pacer.defer_until(start), None);
        pacer.painted(start);
        pacer.painted(start + Duration::from_millis(100));
        assert_eq!(pacer.defer_until(start + Duration::from_millis(109)), None);
    }

    #[test]
    fn a_lone_animation_frame_does_not_delay_the_next_key() {
        let start = Instant::now();
        let mut pacer = FramePacer::new(Some(120_000));
        pacer.painted(start);
        pacer.painted(start + Duration::from_millis(62));
        // A keystroke echo 2 ms after an idle animation frame paints now.
        assert_eq!(pacer.defer_until(start + Duration::from_millis(64)), None);
    }

    #[test]
    fn frames_closer_than_one_interval_make_the_next_one_wait() {
        let start = Instant::now();
        let mut pacer = FramePacer::new(Some(120_000));
        pacer.painted(start);
        let second = start + Duration::from_millis(1);
        pacer.painted(second);
        let due = second + pacer.interval();
        assert_eq!(
            pacer.defer_until(second + Duration::from_millis(1)),
            Some(due)
        );
        assert_eq!(pacer.defer_until(due), None);
    }

    #[test]
    fn a_throttled_burst_stays_throttled() {
        let start = Instant::now();
        let mut pacer = FramePacer::new(Some(120_000));
        pacer.painted(start);
        pacer.painted(start + Duration::from_millis(1));
        let third = start + Duration::from_millis(1) + pacer.interval();
        pacer.painted(third);
        let due = third + pacer.interval();
        assert_eq!(
            pacer.defer_until(third + Duration::from_millis(1)),
            Some(due)
        );
    }

    #[test]
    fn a_pause_ends_the_burst() {
        let start = Instant::now();
        let mut pacer = FramePacer::new(Some(120_000));
        pacer.painted(start);
        pacer.painted(start + Duration::from_millis(1));
        pacer.painted(start + Duration::from_millis(50));
        assert_eq!(pacer.defer_until(start + Duration::from_millis(51)), None);
    }
}
