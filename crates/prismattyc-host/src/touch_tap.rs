//! A finger tap acts like a left click at the same point.
//!
//! The window's click paths (tabs, buttons, prompts, the rail, menus) listen for the cursor and the
//! left button. A touchscreen sends touch events instead, so a tap did nothing. A single-finger tap
//! (down and up within [`TAP_SLOP`] of where it started, with no second finger) becomes the cursor
//! move, left press and left release a mouse click sends at the point where the finger came down.
//! A drag, a second finger or a cancelled touch is not a tap and sends nothing.
//!
//! The window applies this on Linux, where a touchscreen sends no mouse buttons of its own (Wayland
//! sends touches only; X11 moves the cursor with the first finger but presses no button).

use winit::dpi::PhysicalPosition;
use winit::event::{ElementState, MouseButton, Touch, TouchPhase, WindowEvent};

/// How far a finger may move, in logical pixels, and still tap.
pub(crate) const TAP_SLOP: f64 = 10.0;

#[derive(Debug, Clone, Copy)]
struct Down {
    id: u64,
    at: PhysicalPosition<f64>,
    /// Moved past the slop, or another finger came down: not a tap.
    spoiled: bool,
}

/// One window's finger in progress, if any.
#[derive(Debug, Default)]
pub(crate) struct TouchTap {
    down: Option<Down>,
}

impl TouchTap {
    /// Takes a touch event and returns the mouse events a tap stands for (none until a tap ends).
    /// `slop` is [`TAP_SLOP`] in physical pixels (times the window's scale factor).
    pub(crate) fn on_touch(&mut self, touch: &Touch, slop: f64) -> Vec<WindowEvent> {
        match touch.phase {
            TouchPhase::Started => {
                match self.down.as_mut() {
                    // A second finger: whatever this is, it is not a tap.
                    Some(down) => down.spoiled = true,
                    None => {
                        self.down = Some(Down {
                            id: touch.id,
                            at: touch.location,
                            spoiled: false,
                        })
                    }
                }
                Vec::new()
            }
            TouchPhase::Moved => {
                if let Some(down) = self.down.as_mut().filter(|d| d.id == touch.id) {
                    let (dx, dy) = (touch.location.x - down.at.x, touch.location.y - down.at.y);
                    if dx.hypot(dy) > slop {
                        down.spoiled = true;
                    }
                }
                Vec::new()
            }
            TouchPhase::Ended => match self.down {
                Some(down) if down.id == touch.id => {
                    self.down = None;
                    if down.spoiled {
                        return Vec::new();
                    }
                    let device_id = touch.device_id;
                    let button = |state| WindowEvent::MouseInput {
                        device_id,
                        state,
                        button: MouseButton::Left,
                    };
                    vec![
                        WindowEvent::CursorMoved {
                            device_id,
                            position: down.at,
                        },
                        button(ElementState::Pressed),
                        button(ElementState::Released),
                    ]
                }
                _ => Vec::new(),
            },
            TouchPhase::Cancelled => {
                if self.down.is_some_and(|d| d.id == touch.id) {
                    self.down = None;
                }
                Vec::new()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::event::DeviceId;

    fn touch(id: u64, phase: TouchPhase, x: f64, y: f64) -> Touch {
        Touch {
            device_id: DeviceId::dummy(),
            phase,
            location: PhysicalPosition::new(x, y),
            force: None,
            id,
        }
    }

    /// What the events say, in a form a test can compare.
    fn said(events: &[WindowEvent]) -> Vec<String> {
        events
            .iter()
            .map(|e| match e {
                WindowEvent::CursorMoved { position, .. } => {
                    format!("move {} {}", position.x, position.y)
                }
                WindowEvent::MouseInput { state, button, .. } => format!("{button:?} {state:?}"),
                other => format!("other {other:?}"),
            })
            .collect()
    }

    #[test]
    fn a_tap_is_a_left_click_where_the_finger_came_down() {
        let mut t = TouchTap::default();
        assert!(t
            .on_touch(&touch(1, TouchPhase::Started, 120.0, 40.0), 20.0)
            .is_empty());
        let out = t.on_touch(&touch(1, TouchPhase::Ended, 120.0, 40.0), 20.0);
        assert_eq!(said(&out), ["move 120 40", "Left Pressed", "Left Released"]);
    }

    #[test]
    fn a_wobble_within_the_slop_still_taps_at_the_first_point() {
        let mut t = TouchTap::default();
        t.on_touch(&touch(1, TouchPhase::Started, 100.0, 100.0), 20.0);
        t.on_touch(&touch(1, TouchPhase::Moved, 112.0, 108.0), 20.0);
        let out = t.on_touch(&touch(1, TouchPhase::Ended, 112.0, 108.0), 20.0);
        assert_eq!(
            said(&out),
            ["move 100 100", "Left Pressed", "Left Released"]
        );
    }

    #[test]
    fn a_drag_past_the_slop_is_not_a_tap_even_if_it_comes_back() {
        let mut t = TouchTap::default();
        t.on_touch(&touch(1, TouchPhase::Started, 100.0, 100.0), 20.0);
        t.on_touch(&touch(1, TouchPhase::Moved, 100.0, 121.0), 20.0);
        t.on_touch(&touch(1, TouchPhase::Moved, 100.0, 100.0), 20.0);
        assert!(t
            .on_touch(&touch(1, TouchPhase::Ended, 100.0, 100.0), 20.0)
            .is_empty());
    }

    #[test]
    fn a_second_finger_spoils_the_tap_and_neither_finger_clicks() {
        let mut t = TouchTap::default();
        t.on_touch(&touch(1, TouchPhase::Started, 50.0, 50.0), 20.0);
        t.on_touch(&touch(2, TouchPhase::Started, 200.0, 50.0), 20.0);
        assert!(t
            .on_touch(&touch(2, TouchPhase::Ended, 200.0, 50.0), 20.0)
            .is_empty());
        assert!(t
            .on_touch(&touch(1, TouchPhase::Ended, 50.0, 50.0), 20.0)
            .is_empty());
        // The next tap is a tap again.
        t.on_touch(&touch(3, TouchPhase::Started, 70.0, 80.0), 20.0);
        assert_eq!(
            said(&t.on_touch(&touch(3, TouchPhase::Ended, 70.0, 80.0), 20.0)),
            ["move 70 80", "Left Pressed", "Left Released"]
        );
    }

    #[test]
    fn a_cancelled_touch_sends_nothing_and_leaves_no_finger_down() {
        let mut t = TouchTap::default();
        t.on_touch(&touch(1, TouchPhase::Started, 10.0, 10.0), 20.0);
        assert!(t
            .on_touch(&touch(1, TouchPhase::Cancelled, 10.0, 10.0), 20.0)
            .is_empty());
        assert!(t
            .on_touch(&touch(1, TouchPhase::Ended, 10.0, 10.0), 20.0)
            .is_empty());
        t.on_touch(&touch(4, TouchPhase::Started, 30.0, 30.0), 20.0);
        assert_eq!(
            said(&t.on_touch(&touch(4, TouchPhase::Ended, 30.0, 30.0), 20.0)).len(),
            3
        );
    }

    #[test]
    fn the_slop_is_measured_in_the_pixels_it_is_given() {
        // At scale 2 the window passes 2x the logical slop: 15 physical pixels is still a tap.
        let mut t = TouchTap::default();
        t.on_touch(&touch(1, TouchPhase::Started, 0.0, 0.0), TAP_SLOP * 2.0);
        t.on_touch(&touch(1, TouchPhase::Moved, 15.0, 0.0), TAP_SLOP * 2.0);
        assert_eq!(
            t.on_touch(&touch(1, TouchPhase::Ended, 15.0, 0.0), TAP_SLOP * 2.0)
                .len(),
            3
        );
        // At scale 1 the same move is a drag.
        t.on_touch(&touch(2, TouchPhase::Started, 0.0, 0.0), TAP_SLOP);
        t.on_touch(&touch(2, TouchPhase::Moved, 15.0, 0.0), TAP_SLOP);
        assert!(t
            .on_touch(&touch(2, TouchPhase::Ended, 15.0, 0.0), TAP_SLOP)
            .is_empty());
    }
}
