//! Open the system clipboard without stalling on a missing X server.
//!
//! On Linux, `arboard::Clipboard::new()` tries the Wayland data-control
//! protocol when `WAYLAND_DISPLAY` is set and falls back to X11 when that
//! fails. Under a Wayland compositor without data-control and without a
//! running X server, that fallback still dials `DISPLAY` (the local socket,
//! then TCP to localhost), which can block startup until the connect times out.
//!
//! [`open`] keeps arboard's behavior everywhere except that one case: a Wayland
//! session whose X display is not there. Then it only uses the Wayland
//! clipboard and fails fast when the compositor has no data-control protocol.
//! X11 sessions, Wayland sessions with a live X server (for example XWayland on
//! GNOME), macOS and Windows go straight to arboard as before.

#[cfg(any(target_os = "linux", test))]
use std::ffi::OsStr;
#[cfg(any(target_os = "linux", test))]
use std::path::Path;

/// How to reach the clipboard for the current session.
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClipboardRoute {
    /// Let arboard choose (macOS, Windows, X11, Wayland with a live X server).
    Native,
    /// Wayland with no reachable X display: use the Wayland clipboard only.
    WaylandOnly,
}

/// Pick the clipboard route from `WAYLAND_DISPLAY` and `DISPLAY`.
///
/// `path_exists` reports whether a local X socket path exists; it is a
/// parameter so the choice can be tested without a display server.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn clipboard_route(
    wayland_display: Option<&OsStr>,
    display: Option<&OsStr>,
    path_exists: impl Fn(&Path) -> bool,
) -> ClipboardRoute {
    let wayland = wayland_display.is_some_and(|value| !value.is_empty());
    if !wayland || x11_display_present(display, path_exists) {
        ClipboardRoute::Native
    } else {
        ClipboardRoute::WaylandOnly
    }
}

/// Whether `DISPLAY` names an X server that may be reachable.
///
/// Only a local display whose socket is missing counts as absent. Remote and
/// TCP displays (such as SSH forwarding) and values this does not parse are
/// left to the X11 client, which keeps their behavior unchanged.
#[cfg(any(target_os = "linux", test))]
fn x11_display_present(display: Option<&OsStr>, path_exists: impl Fn(&Path) -> bool) -> bool {
    let Some(display) = display.and_then(OsStr::to_str) else {
        // Unset means no X server. A non-UTF-8 value is left to the X11 client.
        return display.is_some();
    };
    if display.is_empty() {
        return false;
    }
    if display.starts_with('/') {
        // launchd-style socket path, optionally followed by `:screen`.
        let path = display.rsplit_once(':').map_or(display, |(path, _)| path);
        return path_exists(Path::new(path));
    }
    let Some((host, rest)) = display.rsplit_once(':') else {
        return true;
    };
    let host = host.strip_prefix("unix/").unwrap_or(host);
    if !host.is_empty() && host != "unix" {
        return true;
    }
    let number = rest.split_once('.').map_or(rest, |(number, _)| number);
    if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return true;
    }
    path_exists(Path::new(&format!("/tmp/.X11-unix/X{number}")))
}

/// Open the system clipboard. Drop-in for `arboard::Clipboard::new()`.
pub(crate) fn open() -> Result<arboard::Clipboard, arboard::Error> {
    #[cfg(target_os = "linux")]
    {
        let route = clipboard_route(
            std::env::var_os("WAYLAND_DISPLAY").as_deref(),
            std::env::var_os("DISPLAY").as_deref(),
            Path::exists,
        );
        // arboard tries Wayland first, so it only reaches X11 when the
        // data-control check below fails. Check first and stop there.
        if route == ClipboardRoute::WaylandOnly
            && wl_clipboard_rs::utils::is_primary_selection_supported().is_err()
        {
            return Err(arboard::Error::ClipboardNotSupported);
        }
    }
    arboard::Clipboard::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn route(wayland: Option<&str>, display: Option<&str>, sockets: &[&str]) -> ClipboardRoute {
        clipboard_route(wayland.map(OsStr::new), display.map(OsStr::new), |path| {
            sockets.iter().any(|socket| Path::new(socket) == path)
        })
    }

    #[test]
    fn x11_session_is_unchanged_even_without_a_socket() {
        assert_eq!(route(None, Some(":0"), &[]), ClipboardRoute::Native);
        assert_eq!(route(Some(""), Some(":0"), &[]), ClipboardRoute::Native);
        assert_eq!(route(None, None, &[]), ClipboardRoute::Native);
    }

    #[test]
    fn wayland_without_display_uses_wayland_only() {
        assert_eq!(
            route(Some("wayland-0"), None, &[]),
            ClipboardRoute::WaylandOnly
        );
        assert_eq!(
            route(Some("wayland-0"), Some(""), &[]),
            ClipboardRoute::WaylandOnly
        );
    }

    #[test]
    fn wayland_with_dead_local_display_uses_wayland_only() {
        assert_eq!(
            route(Some("wayland-0"), Some(":0"), &["/tmp/.X11-unix/X1"]),
            ClipboardRoute::WaylandOnly
        );
        assert_eq!(
            route(Some("wayland-0"), Some("unix:2.0"), &[]),
            ClipboardRoute::WaylandOnly
        );
    }

    #[test]
    fn wayland_with_live_xwayland_keeps_the_x11_fallback() {
        let socket = &["/tmp/.X11-unix/X1"];
        assert_eq!(
            route(Some("wayland-0"), Some(":1"), socket),
            ClipboardRoute::Native
        );
        assert_eq!(
            route(Some("wayland-0"), Some(":1.0"), socket),
            ClipboardRoute::Native
        );
        assert_eq!(
            route(Some("wayland-0"), Some("unix:1"), socket),
            ClipboardRoute::Native
        );
    }

    #[test]
    fn wayland_with_remote_or_unparsed_display_keeps_the_x11_fallback() {
        assert_eq!(
            route(Some("wayland-0"), Some("localhost:10.0"), &[]),
            ClipboardRoute::Native
        );
        assert_eq!(
            route(Some("wayland-0"), Some("weird"), &[]),
            ClipboardRoute::Native
        );
    }

    #[test]
    fn launchd_style_display_checks_its_socket_path() {
        let path = "/private/tmp/launch-x/org.xquartz:0";
        assert_eq!(
            route(Some("wayland-0"), Some(path), &[]),
            ClipboardRoute::WaylandOnly
        );
        assert_eq!(
            route(
                Some("wayland-0"),
                Some(path),
                &["/private/tmp/launch-x/org.xquartz"]
            ),
            ClipboardRoute::Native
        );
    }

    #[test]
    fn local_display_probes_the_numbered_socket() {
        let asked = RefCell::new(Vec::new());
        clipboard_route(
            Some(OsStr::new("wayland-0")),
            Some(OsStr::new(":3.1")),
            |path| {
                asked.borrow_mut().push(path.to_path_buf());
                false
            },
        );
        assert_eq!(
            asked.into_inner(),
            vec![Path::new("/tmp/.X11-unix/X3").to_path_buf()]
        );
    }
}
