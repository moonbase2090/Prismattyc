//! The Windows session end (logoff, restart, shut down).
//!
//! Windows tells top-level windows, not background processes, that the
//! session is ending. The daemon keeps one hidden window on its own thread.
//! On `WM_ENDSESSION` it ends the daemon in order, which saves, and waits a
//! bounded time for that save before it lets Windows go on, because Windows
//! ends the process once the message returns. It never refuses the logoff.

use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;

use std::sync::atomic::{AtomicIsize, Ordering};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, CreateWindowExW, DispatchMessageW, GetMessageW, SetWindowLongPtrW,
    TranslateMessage, GWLP_WNDPROC, MSG, WM_ENDSESSION, WM_QUERYENDSESSION, WNDPROC, WS_OVERLAPPED,
};

/// The built-in procedure of the window's class, for every other message.
static ORIGINAL: AtomicIsize = AtomicIsize::new(0);

/// How long the session end waits for the save.
pub const SAVE_WAIT: Duration = Duration::from_secs(5);

static ON_END: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();
static SAVED: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

/// Watch for the session end and call `on_end` once when it comes, on the
/// window's thread, then wait up to [`SAVE_WAIT`] for [`saved`].
pub fn start(on_end: impl Fn() + Send + Sync + 'static) -> std::io::Result<()> {
    let _ = ON_END.set(Box::new(on_end));
    std::thread::Builder::new()
        .name("pmuxd-session-end".into())
        .spawn(|| {
            // A built-in class needs no registration; the window gets this
            // module's procedure once it exists.
            let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
            let title: Vec<u16> = "PrismattycSessionEnd\0".encode_utf16().collect();
            // SAFETY: the strings outlive the calls; a null parent, menu and
            // instance make a plain top-level window, which stays hidden.
            unsafe {
                // A hidden top-level window: message-only windows do not get
                // the session-end broadcast.
                let window = CreateWindowExW(
                    0,
                    class.as_ptr(),
                    title.as_ptr(),
                    WS_OVERLAPPED,
                    0,
                    0,
                    0,
                    0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                );
                if window.is_null() {
                    return;
                }
                let original =
                    SetWindowLongPtrW(window, GWLP_WNDPROC, window_proc as *const () as isize);
                ORIGINAL.store(original, Ordering::SeqCst);
                let mut message: MSG = std::mem::zeroed();
                while GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
        })?;
    Ok(())
}

/// Called by the daemon once its save is written.
pub fn saved() {
    let (done, signal) = &SAVED;
    if let Ok(mut done) = done.lock() {
        *done = true;
        signal.notify_all();
    }
}

fn wait_for_save() {
    let (done, signal) = &SAVED;
    if let Ok(done) = done.lock() {
        let _ = signal.wait_timeout_while(done, SAVE_WAIT, |done| !*done);
    }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        // Never block the logoff; the save happens at WM_ENDSESSION.
        WM_QUERYENDSESSION => 1,
        WM_ENDSESSION => {
            if wparam != 0 {
                if let Some(on_end) = ON_END.get() {
                    on_end();
                }
                wait_for_save();
            }
            0
        }
        // SAFETY: the class's own procedure, saved when it was replaced,
        // handles every other message.
        _ => unsafe {
            let original: WNDPROC =
                std::mem::transmute::<isize, WNDPROC>(ORIGINAL.load(Ordering::SeqCst));
            CallWindowProcW(original, window, message, wparam, lparam)
        },
    }
}
