// SPDX-License-Identifier: MIT
//! Display-link tick that stamps the first screen refresh after a traced key's
//! frame was committed. Only armed while `PRISMATTYC_KEY_TRACE` has a frame
//! waiting, so the link stays paused otherwise.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, sel, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::NSView;
use objc2_foundation::{NSObject, NSObjectProtocol, NSRunLoop, NSRunLoopCommonModes};
use objc2_quartz_core::{CACurrentMediaTime, CADisplayLink};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::Window;

define_class!(
    // SAFETY: NSObject has no subclassing requirements and the class has no Drop.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    struct KeyVisibleTick;

    // SAFETY: `NSObjectProtocol` has no safety requirements.
    unsafe impl NSObjectProtocol for KeyVisibleTick {}

    impl KeyVisibleTick {
        #[unsafe(method(tick:))]
        fn tick(&self, link: &CADisplayLink) {
            let ahead = (link.targetTimestamp() - CACurrentMediaTime()).max(0.0);
            link.setPaused(true);
            crate::key_trace::visible(Instant::now() + Duration::from_secs_f64(ahead));
        }
    }
);

struct Armed {
    link: Retained<CADisplayLink>,
    _target: Retained<KeyVisibleTick>,
}

thread_local! {
    static LINK: RefCell<Option<Armed>> = const { RefCell::new(None) };
}

/// Unpause the display link for the next refresh, creating it on first use.
pub(crate) fn arm(window: &Window) {
    LINK.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            *slot = create(window);
        }
        if let Some(armed) = slot.as_ref() {
            armed.link.setPaused(false);
        }
    });
}

fn create(window: &Window) -> Option<Armed> {
    let mtm = MainThreadMarker::new()?;
    let handle = window.window_handle().ok()?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return None;
    };
    // SAFETY: winit's AppKit handle is a live NSView owned by the window.
    let view: &NSView = unsafe { &*handle.ns_view.as_ptr().cast() };
    if !view.respondsToSelector(sel!(displayLinkWithTarget:selector:)) {
        return None;
    }
    let target: Retained<KeyVisibleTick> = unsafe { msg_send![KeyVisibleTick::alloc(mtm), init] };
    // SAFETY: `target` implements `tick:` with one CADisplayLink argument.
    let link = unsafe {
        view.displayLinkWithTarget_selector(
            <KeyVisibleTick as AsRef<AnyObject>>::as_ref(&target),
            sel!(tick:),
        )
    };
    link.setPaused(true);
    // SAFETY: the link is added once to the main run loop in the common modes.
    unsafe { link.addToRunLoop_forMode(&NSRunLoop::mainRunLoop(), NSRunLoopCommonModes) };
    Some(Armed {
        link,
        _target: target,
    })
}
