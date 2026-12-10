//! macOS menu integration (menu bar and Dock menu).
//!
//! winit 0.30 owns the `NSApplicationDelegate`. To surface a Dock right-click
//! "New Window", we add `applicationDockMenu:` to winit's delegate class at
//! runtime (Task 4 spiked delegate reachability; Task 7 promotes it to a real
//! injection wired to the same action target as the File menu, Task 5).

use std::ptr;
use std::sync::OnceLock;

use objc2::ffi as objc2_ffi;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, Sel};
use objc2::{define_class, msg_send, sel, DefinedClass, Encode, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAlertSecondButtonReturn, NSApplication,
    NSControlStateValueOff, NSControlStateValueOn, NSEventModifierFlags, NSMenu, NSMenuItem,
    NSModalResponseOK, NSResponder, NSSavePanel, NSView,
};
use objc2_foundation::{NSObjectProtocol, NSString};
use winit::event_loop::EventLoopProxy;

use crate::keybind::{Action, Chord, KeyMap, KeySpec};
use crate::update_notes::{release_notes_url, update_notice_text};
use crate::UserAction;

/// The Dock right-click menu items this app installs. Pure and AppKit-free
/// so it is unit-testable without a display (Task 7).
pub fn dock_menu_titles() -> &'static [&'static str] {
    &["New Window"]
}

/// A menu item that sends an AppKit standard action through the responder
/// chain (no explicit target), so the system handles it.
fn standard_item(
    mtm: MainThreadMarker,
    title: &str,
    action: Sel,
    key: &str,
    modifiers: NSEventModifierFlags,
) -> Retained<NSMenuItem> {
    let item = NSMenuItem::new(mtm);
    item.setTitle(&NSString::from_str(title));
    item.setKeyEquivalent(&NSString::from_str(key));
    item.setKeyEquivalentModifierMask(modifiers);
    // SAFETY: each `action` is a standard `NSApplication`/`NSWindow` selector
    // with the one-argument action signature; no target means the responder
    // chain delivers it.
    unsafe {
        item.setAction(Some(action));
    }
    item
}

/// Adds the standard Window menu (Minimize, Zoom) to `main_menu`. Both items
/// have no explicit target, so AppKit routes them to the key window through
/// the responder chain.
fn add_window_menu(mtm: MainThreadMarker, main_menu: &NSMenu, keymap: &KeyMap) -> Retained<NSMenu> {
    let window_menu_item = NSMenuItem::new(mtm);
    window_menu_item.setTitle(&NSString::from_str("Window"));
    let window_menu = NSMenu::new(mtm);
    window_menu.setTitle(&NSString::from_str("Window"));

    let minimize_item = NSMenuItem::new(mtm);
    minimize_item.setTitle(&NSString::from_str("Minimize"));
    let (key, modifiers) = menu_binding_shortcut(keymap, "minimize");
    minimize_item.setKeyEquivalent(&NSString::from_str(&key));
    minimize_item.setKeyEquivalentModifierMask(modifiers);
    // SAFETY: `performMiniaturize:` is a standard `NSWindow` action; leaving
    // the target unset routes it through the responder chain.
    unsafe {
        minimize_item.setAction(Some(sel!(performMiniaturize:)));
    }
    window_menu.addItem(&minimize_item);

    let zoom_item = NSMenuItem::new(mtm);
    zoom_item.setTitle(&NSString::from_str("Zoom"));
    // SAFETY: `performZoom:` is a standard `NSWindow` action; leaving the
    // target unset routes it through the responder chain.
    unsafe {
        zoom_item.setAction(Some(sel!(performZoom:)));
    }
    window_menu.addItem(&zoom_item);

    window_menu_item.setSubmenu(Some(&window_menu));
    main_menu.addItem(&window_menu_item);
    window_menu
}

/// Backing storage for `NewWindowTarget`'s selector-callable state.
struct NewWindowTargetIvars {
    proxy: EventLoopProxy<UserAction>,
}

define_class!(
    // SAFETY:
    // - The superclass NSResponder has no subclassing requirements.
    // - `NewWindowTarget` does not implement `Drop`.
    #[unsafe(super = NSResponder)]
    #[thread_kind = MainThreadOnly]
    #[ivars = NewWindowTargetIvars]
    struct NewWindowTarget;

    // SAFETY: `NSObjectProtocol` has no safety requirements.
    unsafe impl NSObjectProtocol for NewWindowTarget {}

    impl NewWindowTarget {
        /// Action target for the File > New Window menu item. Forwards to the
        /// winit event loop so window creation
        /// happens on `ApplicationHandler::user_event`, same path as the
        /// (later) Dock menu (Task 7).
        #[unsafe(method(newWindow:))]
        fn new_window(&self, _sender: Option<&AnyObject>) {
            let _ = self.ivars().proxy.send_event(UserAction::NewWindow);
        }

        #[unsafe(method(copy:))]
        fn copy(&self, _sender: Option<&AnyObject>) {
            let _ = self.ivars().proxy.send_event(UserAction::RunAction(Action::Copy));
        }

        #[unsafe(method(paste:))]
        fn paste(&self, _sender: Option<&AnyObject>) {
            let _ = self.ivars().proxy.send_event(UserAction::RunAction(Action::Paste));
        }

        #[unsafe(method(selectAll:))]
        fn select_all(&self, _sender: Option<&AnyObject>) {
            let _ = self.ivars().proxy.send_event(UserAction::RunAction(Action::SelectAll));
        }

        #[unsafe(method(saveSessionConfiguration:))]
        fn save_session_configuration(&self, _sender: Option<&AnyObject>) {
            let panel = NSSavePanel::savePanel(self.mtm());
            panel.setTitle(Some(&NSString::from_str("Save Session Configuration")));
            panel.setMessage(Some(&NSString::from_str("Save session names, folders, launch commands and pane layouts. Unsaved work inside programs is not saved. Choose a new filename to keep existing backups.")));
            panel.setNameFieldStringValue(&NSString::from_str("Prismattyc Sessions.json"));
            panel.setCanCreateDirectories(true);
            if panel.runModal() != NSModalResponseOK { return; }
            let Some(path) = panel.URL().and_then(|url| url.path()) else { return; };
            let path = std::path::PathBuf::from(path.to_string());
            let proxy = self.ivars().proxy.clone();
            let pmux = crate::find_mux_bin();
            std::thread::spawn(move || {
                let result = save_configuration(&pmux, &path);
                let _ = proxy.send_event(UserAction::SessionConfigurationSaved(result));
            });
        }

        #[unsafe(method(openHelp:))]
        fn open_help(&self, sender: Option<&AnyObject>) {
            let Some(sender) = sender else { return };
            let tag: isize = unsafe { msg_send![sender, tag] };
            let url = match -tag - 1 {
                0 => "https://github.com/moonbase2090/Prismattyc/wiki",
                1 => "https://github.com/moonbase2090/Prismattyc/issues/new",
                2 => "https://github.com/moonbase2090/Prismattyc/releases",
                _ => return,
            };
            let _ = crate::open_url(url);
        }

        #[unsafe(method(checkForUpdates:))]
        fn check_for_updates(&self, _sender: Option<&AnyObject>) {
            let _ = self.ivars().proxy.send_event(UserAction::CheckForUpdates);
        }

        #[unsafe(method(toggleAutomaticUpdateChecks:))]
        fn toggle_automatic_update_checks(&self, _sender: Option<&AnyObject>) {
            let _ = self
                .ivars()
                .proxy
                .send_event(UserAction::ToggleAutomaticUpdateChecks);
        }

        #[unsafe(method(rollbackUpdate:))]
        fn rollback_update(&self, _sender: Option<&AnyObject>) {
            let _ = self.ivars().proxy.send_event(UserAction::RollbackUpdate);
        }

        #[unsafe(method(safeRestart:))]
        fn safe_restart(&self, _sender: Option<&AnyObject>) {
            let _ = self.ivars().proxy.send_event(UserAction::SafeRestart);
        }

        /// Runs the host action at `MENU_HOST_ACTIONS[tag]` on the focused
        /// window, the same dispatch the keymap uses.
        #[unsafe(method(runAction:))]
        fn run_action(&self, sender: Option<&AnyObject>) {
            let Some(sender) = sender else { return };
            // SAFETY: `sender` is the NSMenuItem that invoked this action, and
            // `tag` is a plain NSInteger getter on NSMenuItem.
            let tag: isize = unsafe { msg_send![sender, tag] };
            let Some((_, action)) = usize::try_from(tag - 1)
                .ok()
                .and_then(|index| MENU_HOST_ACTIONS.get(index))
            else {
                return;
            };
            let _ = self.ivars().proxy.send_event(UserAction::RunAction(*action));
        }
    }
);

/// Menu tags are one-based indices, leaving zero for native AppKit items.
const MENU_HOST_ACTIONS: &[(&str, Action)] = &[
    ("Copy", Action::Copy),
    ("Paste", Action::Paste),
    ("Select All", Action::SelectAll),
    ("Find…", Action::Find),
    ("Zoom In", Action::IncreaseFontSize),
    ("Zoom Out", Action::DecreaseFontSize),
    ("Actual Size", Action::ResetFontSize),
    ("Toggle Sidebar", Action::SidebarCollapse),
    ("Zoom Pane", Action::ZoomPane),
    ("Theme…", Action::ThemePicker),
    ("New Window", Action::NewWindow),
    ("New Tab", Action::NewTab),
    ("New Pane", Action::SplitRight),
    ("Close Pane", Action::ClosePane),
    ("Close Tab", Action::CloseTab),
    ("New Session", Action::NewSessionTab),
    ("Open Space…", Action::OpenSpace),
    ("Settings…", Action::FullSettings),
    ("Quit Prismattyc", Action::Quit),
];

fn key_equivalent(chord: Chord) -> Option<(String, NSEventModifierFlags)> {
    let key = match chord.key {
        KeySpec::Char(ch) => ch.to_string(),
        KeySpec::Named(named) => match named {
            crate::keybind::KeyName::Enter => "\r".into(),
            crate::keybind::KeyName::Tab => "\t".into(),
            crate::keybind::KeyName::Space => " ".into(),
            crate::keybind::KeyName::Escape => "\u{1b}".into(),
            crate::keybind::KeyName::Backspace => "\u{8}".into(),
            crate::keybind::KeyName::Delete => "\u{f728}".into(),
            crate::keybind::KeyName::ArrowUp => "\u{f700}".into(),
            crate::keybind::KeyName::ArrowDown => "\u{f701}".into(),
            crate::keybind::KeyName::ArrowLeft => "\u{f702}".into(),
            crate::keybind::KeyName::ArrowRight => "\u{f703}".into(),
            crate::keybind::KeyName::Insert => "\u{f727}".into(),
            crate::keybind::KeyName::Paste
            | crate::keybind::KeyName::ContextMenu
            | crate::keybind::KeyName::MouseLeft
            | crate::keybind::KeyName::MouseRight
            | crate::keybind::KeyName::MouseMiddle => return None,
            crate::keybind::KeyName::F1 => "\u{f704}".into(),
            crate::keybind::KeyName::F2 => "\u{f705}".into(),
            crate::keybind::KeyName::F3 => "\u{f706}".into(),
            crate::keybind::KeyName::F4 => "\u{f707}".into(),
            crate::keybind::KeyName::F5 => "\u{f708}".into(),
            crate::keybind::KeyName::F6 => "\u{f709}".into(),
            crate::keybind::KeyName::F7 => "\u{f70a}".into(),
            crate::keybind::KeyName::F8 => "\u{f70b}".into(),
            crate::keybind::KeyName::F9 => "\u{f70c}".into(),
            crate::keybind::KeyName::F10 => "\u{f70d}".into(),
            crate::keybind::KeyName::F11 => "\u{f70e}".into(),
            crate::keybind::KeyName::F12 => "\u{f70f}".into(),
            crate::keybind::KeyName::F13 => "\u{f710}".into(),
            crate::keybind::KeyName::F14 => "\u{f711}".into(),
            crate::keybind::KeyName::F15 => "\u{f712}".into(),
            crate::keybind::KeyName::F16 => "\u{f713}".into(),
            crate::keybind::KeyName::F17 => "\u{f714}".into(),
            crate::keybind::KeyName::F18 => "\u{f715}".into(),
            crate::keybind::KeyName::F19 => "\u{f716}".into(),
            crate::keybind::KeyName::F20 => "\u{f717}".into(),
            crate::keybind::KeyName::F21 => "\u{f718}".into(),
            crate::keybind::KeyName::F22 => "\u{f719}".into(),
            crate::keybind::KeyName::F23 => "\u{f71a}".into(),
            crate::keybind::KeyName::F24 => "\u{f71b}".into(),
            crate::keybind::KeyName::Home => "\u{f729}".into(),
            crate::keybind::KeyName::End => "\u{f72b}".into(),
            crate::keybind::KeyName::PageUp => "\u{f72c}".into(),
            crate::keybind::KeyName::PageDown => "\u{f72d}".into(),
        },
    };
    let mut modifiers = NSEventModifierFlags::empty();
    modifiers.set(NSEventModifierFlags::Command, chord.super_key);
    modifiers.set(NSEventModifierFlags::Control, chord.ctrl);
    modifiers.set(NSEventModifierFlags::Option, chord.alt);
    modifiers.set(NSEventModifierFlags::Shift, chord.shift);
    Some((key, modifiers))
}

fn set_action_shortcut(item: &NSMenuItem, keymap: &KeyMap, action: Action) {
    let mut chords = keymap.chords(action);
    // Prefer the platform's Command binding when there are portable aliases.
    chords.sort_by_key(|chord| !chord.super_key);
    let (key, modifiers) = chords
        .into_iter()
        .find_map(key_equivalent)
        .unwrap_or_else(|| (String::new(), NSEventModifierFlags::empty()));
    item.setKeyEquivalent(&NSString::from_str(&key));
    item.setKeyEquivalentModifierMask(modifiers);
}

/// Standard menu items whose shortcuts are `macos_menu` context bindings:
/// selector, binding name.
const MENU_ITEM_BINDINGS: &[(&str, &str)] = &[
    ("undo:", "undo"),
    ("redo:", "redo"),
    ("cut:", "cut"),
    ("hide:", "hide"),
    ("hideOtherApplications:", "hide_others"),
    ("performMiniaturize:", "minimize"),
];

/// The key equivalent the keymap gives a `macos_menu` binding; empty when
/// it is unbound or has no menu form.
fn menu_binding_shortcut(keymap: &KeyMap, name: &str) -> (String, NSEventModifierFlags) {
    keymap
        .contexts()
        .chords(crate::keybind::Context::MacosMenu, name)
        .into_iter()
        .find_map(|binding| key_equivalent(binding.chord))
        .unwrap_or_else(|| (String::new(), NSEventModifierFlags::empty()))
}

/// A standard item whose shortcut comes from a `macos_menu` binding.
fn bound_standard_item(
    mtm: MainThreadMarker,
    title: &str,
    action: Sel,
    keymap: &KeyMap,
    name: &str,
) -> Retained<NSMenuItem> {
    let (key, modifiers) = menu_binding_shortcut(keymap, name);
    standard_item(mtm, title, action, &key, modifiers)
}

/// Refresh visible equivalents when the authoritative keymap reloads.
pub fn refresh_shortcuts(keymap: &KeyMap) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let Some(menu) = NSApplication::sharedApplication(mtm).mainMenu() else {
        return;
    };
    refresh_menu_shortcuts(&menu, keymap);
}

fn refresh_menu_shortcuts(menu: &NSMenu, keymap: &KeyMap) {
    for item in menu.itemArray() {
        if let Some(submenu) = item.submenu() {
            refresh_menu_shortcuts(&submenu, keymap);
        }
        if let Some(selector) = item.action() {
            if let Some((_, name)) = MENU_ITEM_BINDINGS
                .iter()
                .find(|(sel_name, _)| selector.name().to_str() == Ok(*sel_name))
            {
                let (key, modifiers) = menu_binding_shortcut(keymap, name);
                item.setKeyEquivalent(&NSString::from_str(&key));
                item.setKeyEquivalentModifierMask(modifiers);
            }
        }
        if let Some((title, action)) = item
            .tag()
            .checked_sub(1)
            .and_then(|tag| usize::try_from(tag).ok())
            .and_then(|index| MENU_HOST_ACTIONS.get(index))
        {
            if item.action() == Some(action_selector(*action)) && item.title().to_string() == *title
            {
                set_action_shortcut(&item, keymap, *action);
            }
        }
    }
}

fn action_selector(action: Action) -> Sel {
    match action {
        Action::Copy => sel!(copy:),
        Action::Paste => sel!(paste:),
        Action::SelectAll => sel!(selectAll:),
        _ => sel!(runAction:),
    }
}

/// Insert a window-owned clipboard fallback after its content view. Native
/// dialog editors remain earlier responders for standard clipboard actions.
pub fn install_clipboard_responder(
    window: &winit::window::Window,
    proxy: EventLoopProxy<UserAction>,
) -> Option<Retained<NSResponder>> {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let mtm = MainThreadMarker::new()?;
    let handle = window.window_handle().ok()?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return None;
    };
    // SAFETY: winit supplies a live NSView. The returned responder is retained
    // by HostState for this window's lifetime; its original chain is preserved.
    let view: &NSView = unsafe { &*handle.ns_view.as_ptr().cast() };
    let responder = NewWindowTarget::new(mtm, proxy);
    unsafe {
        responder.setNextResponder(view.nextResponder().as_deref());
        view.setNextResponder(Some(&responder));
    }
    Some(responder.into_super())
}

/// Builds a menu item for `MENU_HOST_ACTIONS[index]`, wired to `target`.
fn host_action_item(
    mtm: MainThreadMarker,
    target: &NewWindowTarget,
    index: usize,
    keymap: &KeyMap,
) -> Retained<NSMenuItem> {
    let item = NSMenuItem::new(mtm);
    let (title, action) = MENU_HOST_ACTIONS[index];
    item.setTitle(&NSString::from_str(title));
    item.setTag(index as isize + 1);
    set_action_shortcut(&item, keymap, action);
    // SAFETY: `runAction:` is defined on `NewWindowTarget` above and takes the
    // one-argument action signature AppKit expects; `target` outlives the menu.
    unsafe {
        if !matches!(action, Action::Copy | Action::Paste | Action::SelectAll) {
            item.setTarget(Some(target));
        }
        item.setAction(Some(action_selector(action)));
    }
    item
}

/// Adds the Edit menu and the host-backed View items to `main_menu`. Copy,
/// Paste and the zoom items run through the keymap; Enter Full Screen uses
/// AppKit's own action.
fn add_edit_and_view_menus(
    mtm: MainThreadMarker,
    target: &NewWindowTarget,
    main_menu: &NSMenu,
    keymap: &KeyMap,
) {
    let edit_menu_item = NSMenuItem::new(mtm);
    edit_menu_item.setTitle(&NSString::from_str("Edit"));
    let edit_menu = NSMenu::new(mtm);
    edit_menu.setTitle(&NSString::from_str("Edit"));
    for (title, action, name) in [
        ("Undo", sel!(undo:), "undo"),
        ("Redo", sel!(redo:), "redo"),
        ("Cut", sel!(cut:), "cut"),
    ] {
        edit_menu.addItem(&bound_standard_item(mtm, title, action, keymap, name));
    }
    edit_menu.addItem(&NSMenuItem::separatorItem(mtm));
    for index in 0..=3 {
        edit_menu.addItem(&host_action_item(mtm, target, index, keymap));
    }
    edit_menu_item.setSubmenu(Some(&edit_menu));
    main_menu.addItem(&edit_menu_item);

    let view_menu_item = NSMenuItem::new(mtm);
    view_menu_item.setTitle(&NSString::from_str("View"));
    let view_menu = NSMenu::new(mtm);
    view_menu.setTitle(&NSString::from_str("View"));
    for index in 4..10 {
        view_menu.addItem(&host_action_item(mtm, target, index, keymap));
    }
    view_menu.addItem(&NSMenuItem::separatorItem(mtm));
    view_menu.addItem(&standard_item(
        mtm,
        "Enter Full Screen",
        sel!(toggleFullScreen:),
        "",
        NSEventModifierFlags::empty(),
    ));
    view_menu_item.setSubmenu(Some(&view_menu));
    main_menu.addItem(&view_menu_item);
}

impl NewWindowTarget {
    fn new(mtm: MainThreadMarker, proxy: EventLoopProxy<UserAction>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(NewWindowTargetIvars { proxy });
        // SAFETY: The signature of `NSObject`'s `init` method is correct.
        unsafe { msg_send![super(this), init] }
    }
}

/// `Retained<NewWindowTarget>` is `!Send + !Sync` (main-thread-only AppKit
/// object), but a `static` needs `Sync` to be legal. Wrap it: every access
/// this module makes is gated behind a fresh `MainThreadMarker::new()`
/// check, so it never actually crosses threads in practice.
struct MainThreadOnlyBox(#[allow(dead_code)] Retained<NewWindowTarget>);
// SAFETY: only ever constructed and read from the main thread (guarded by
// `MainThreadMarker` at both call sites in this module).
unsafe impl Send for MainThreadOnlyBox {}
// SAFETY: see above.
unsafe impl Sync for MainThreadOnlyBox {}

/// Keeps the action-target object alive for the process lifetime; AppKit
/// only holds a weak-ish reference via `setTarget`, and menu items do not
/// retain arbitrary targets the way they retain submenus.
static NEW_WINDOW_TARGET: OnceLock<MainThreadOnlyBox> = OnceLock::new();

struct MainThreadOnlyMenuItemBox(#[allow(dead_code)] Retained<NSMenuItem>);
// SAFETY: the item is created and read only while a MainThreadMarker exists.
unsafe impl Send for MainThreadOnlyMenuItemBox {}
// SAFETY: see above.
unsafe impl Sync for MainThreadOnlyMenuItemBox {}

static AUTOMATIC_UPDATE_ITEM: OnceLock<MainThreadOnlyMenuItemBox> = OnceLock::new();

/// Installs the real macOS menu bar: an application submenu (required by
/// AppKit for `NSApp.mainMenu` to behave), File, Edit, View, Window, and Help.
/// Menu shortcuts come from the configurable host keymap. Must run
/// on the main thread, before or shortly after launch so the
/// menu and key equivalent are live from the first window (Task 5).
pub fn install_main_menu(
    proxy: EventLoopProxy<UserAction>,
    automatic_checks: bool,
    keymap: &KeyMap,
) {
    let Some(mtm) = MainThreadMarker::new() else {
        eprintln!("prismattyc-host: menu bar: not main thread; skipping install");
        return;
    };

    let target = NewWindowTarget::new(mtm, proxy);
    let _ = NEW_WINDOW_TARGET.set(MainThreadOnlyBox(target.clone()));

    let main_menu = NSMenu::new(mtm);

    // Application submenu: AppKit requires the main menu's first item to
    // carry a submenu for the app menu (bold app name) to render correctly.
    let app_menu_item = NSMenuItem::new(mtm);
    let app_menu = NSMenu::new(mtm);
    app_menu.addItem(&standard_item(
        mtm,
        "About Prismattyc",
        sel!(orderFrontStandardAboutPanel:),
        "",
        NSEventModifierFlags::empty(),
    ));
    app_menu.addItem(&NSMenuItem::separatorItem(mtm));
    let check_item = NSMenuItem::new(mtm);
    check_item.setTitle(&NSString::from_str("Check for Updates…"));
    // SAFETY: `target` is retained for the app lifetime and implements this
    // selector with AppKit's one-argument action signature.
    unsafe {
        check_item.setTarget(Some(&target));
        check_item.setAction(Some(sel!(checkForUpdates:)));
    }
    app_menu.addItem(&check_item);

    let automatic_item = NSMenuItem::new(mtm);
    automatic_item.setTitle(&NSString::from_str("Automatically Check for Updates"));
    automatic_item.setState(if automatic_checks {
        NSControlStateValueOn
    } else {
        NSControlStateValueOff
    });
    unsafe {
        automatic_item.setTarget(Some(&target));
        automatic_item.setAction(Some(sel!(toggleAutomaticUpdateChecks:)));
    }
    let _ = AUTOMATIC_UPDATE_ITEM.set(MainThreadOnlyMenuItemBox(automatic_item.clone()));
    app_menu.addItem(&automatic_item);

    let rollback_item = NSMenuItem::new(mtm);
    rollback_item.setTitle(&NSString::from_str("Roll Back Last Update…"));
    unsafe {
        rollback_item.setTarget(Some(&target));
        rollback_item.setAction(Some(sel!(rollbackUpdate:)));
    }
    app_menu.addItem(&rollback_item);
    let restart_item = NSMenuItem::new(mtm);
    restart_item.setTitle(&NSString::from_str("Restart…"));
    // SAFETY: as for the items above.
    unsafe {
        restart_item.setTarget(Some(&target));
        restart_item.setAction(Some(sel!(safeRestart:)));
    }
    app_menu.addItem(&restart_item);
    app_menu.addItem(&NSMenuItem::separatorItem(mtm));
    app_menu.addItem(&host_action_item(mtm, &target, 17, keymap));
    app_menu.addItem(&NSMenuItem::separatorItem(mtm));
    let services_menu = NSMenu::new(mtm);
    let services_item = NSMenuItem::new(mtm);
    services_item.setTitle(&NSString::from_str("Services"));
    services_item.setSubmenu(Some(&services_menu));
    app_menu.addItem(&services_item);
    app_menu.addItem(&NSMenuItem::separatorItem(mtm));
    app_menu.addItem(&bound_standard_item(
        mtm,
        "Hide Prismattyc",
        sel!(hide:),
        keymap,
        "hide",
    ));
    app_menu.addItem(&bound_standard_item(
        mtm,
        "Hide Others",
        sel!(hideOtherApplications:),
        keymap,
        "hide_others",
    ));
    app_menu.addItem(&standard_item(
        mtm,
        "Show All",
        sel!(unhideAllApplications:),
        "",
        NSEventModifierFlags::empty(),
    ));
    app_menu.addItem(&NSMenuItem::separatorItem(mtm));

    app_menu.addItem(&host_action_item(mtm, &target, 18, keymap));
    app_menu_item.setSubmenu(Some(&app_menu));
    main_menu.addItem(&app_menu_item);

    let file_menu_item = NSMenuItem::new(mtm);
    file_menu_item.setTitle(&NSString::from_str("File"));
    let file_menu = NSMenu::new(mtm);
    file_menu.setTitle(&NSString::from_str("File"));
    for index in 10..17 {
        file_menu.addItem(&host_action_item(mtm, &target, index, keymap));
    }
    file_menu.addItem(&NSMenuItem::separatorItem(mtm));
    let save_item = NSMenuItem::new(mtm);
    save_item.setTitle(&NSString::from_str("Save Session Configuration…"));
    unsafe {
        save_item.setTarget(Some(&target));
        save_item.setAction(Some(sel!(saveSessionConfiguration:)));
    }
    file_menu.addItem(&save_item);
    file_menu_item.setSubmenu(Some(&file_menu));
    main_menu.addItem(&file_menu_item);

    add_edit_and_view_menus(mtm, &target, &main_menu, keymap);
    let window_menu = add_window_menu(mtm, &main_menu, keymap);

    let help_menu = NSMenu::new(mtm);
    help_menu.setTitle(&NSString::from_str("Help"));
    for (index, title) in ["Prismattyc Help", "Report an Issue…", "Release Notes"]
        .iter()
        .enumerate()
    {
        let item = NSMenuItem::new(mtm);
        item.setTitle(&NSString::from_str(title));
        // Negative tags distinguish Help items from host-action tags.
        item.setTag(-(index as isize) - 1);
        unsafe {
            item.setTarget(Some(&target));
            item.setAction(Some(sel!(openHelp:)));
        }
        help_menu.addItem(&item);
    }
    let help_item = NSMenuItem::new(mtm);
    help_item.setTitle(&NSString::from_str("Help"));
    help_item.setSubmenu(Some(&help_menu));
    main_menu.addItem(&help_item);
    let app = NSApplication::sharedApplication(mtm);
    app.setHelpMenu(Some(&help_menu));
    app.setMainMenu(Some(&main_menu));
    // AppKit fills this menu with the open windows and keeps it updated.
    app.setWindowsMenu(Some(&window_menu));
    app.setServicesMenu(Some(&services_menu));
    eprintln!("prismattyc-host: menu bar installed (Check for Updates)");
}

fn save_configuration(pmux: &std::path::Path, path: &std::path::Path) -> Result<String, String> {
    let output = prismattyc_process::spawn(
        prismattyc_process::capture_command(pmux)
            .args(["session-config", "save"])
            .arg(path),
    )
    .and_then(std::process::Child::wait_with_output)
    .map_err(|error| format!("Could not start the session configuration save: {error}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
    }
}

pub fn set_automatic_checks_enabled(enabled: bool) {
    let Some(_mtm) = MainThreadMarker::new() else {
        return;
    };
    if let Some(item) = AUTOMATIC_UPDATE_ITEM.get() {
        item.0.setState(if enabled {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
    }
}

pub fn prompt_update(version: &str, release_notes: &str) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(&format!(
        "Prismattyc {version} is available"
    )));
    alert.setInformativeText(&NSString::from_str(&update_notice_text(release_notes)));
    alert.addButtonWithTitle(&NSString::from_str("Review Update"));
    alert.addButtonWithTitle(&NSString::from_str("Release Notes"));
    alert.addButtonWithTitle(&NSString::from_str("Later"));
    // Release Notes opens the full notes in the browser and keeps the
    // choice open, so the update can still be reviewed afterwards.
    loop {
        let choice = alert.runModal();
        if choice != NSAlertSecondButtonReturn {
            return choice == NSAlertFirstButtonReturn;
        }
        let _ = crate::open_url(&release_notes_url(version));
    }
}

pub fn confirm_rollback() -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Roll Back Prismattyc?"));
    alert.setInformativeText(&NSString::from_str(
        "Restore the previous verified release. The app will restart.",
    ));
    alert.addButtonWithTitle(&NSString::from_str("Roll Back"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    alert.runModal() == NSAlertFirstButtonReturn
}

pub fn confirm_restart(preview: &str) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Restart Prismattyc?"));
    alert.setInformativeText(&NSString::from_str(preview));
    alert.addButtonWithTitle(&NSString::from_str("Restart"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    alert.runModal() == NSAlertFirstButtonReturn
}

pub fn show_update_message(title: &str, message: &str) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(message));
    alert.addButtonWithTitle(&NSString::from_str("OK"));
    let _ = alert.runModal();
}

/// The `applicationDockMenu:` implementation added to winit's delegate
/// class. Builds a fresh one-item NSMenu ("New Window") targeting the
/// shared `NEW_WINDOW_TARGET` (installed by `install_main_menu`, Task 5) so
/// the Dock item and the File-menu item drive the same action object.
///
/// # Safety / FFI contract
/// This is called directly by the Objective-C runtime on every Dock
/// right-click, so it must never unwind across the FFI boundary (unwinding
/// into ObjC frames is UB). The body is wrapped in `catch_unwind` as a
/// defensive backstop; the empty-`OnceLock` and non-main-thread cases are
/// handled by returning null/an empty menu rather than panicking.
extern "C-unwind" fn application_dock_menu_imp(
    _this: *mut AnyObject,
    _cmd: Sel,
    _sender: *mut AnyObject,
) -> *mut NSMenu {
    std::panic::catch_unwind(|| -> *mut NSMenu {
        let Some(mtm) = MainThreadMarker::new() else {
            return ptr::null_mut();
        };
        let menu = NSMenu::new(mtm);
        if let Some(boxed) = NEW_WINDOW_TARGET.get() {
            let target = &boxed.0;
            for title in dock_menu_titles() {
                let item = NSMenuItem::new(mtm);
                item.setTitle(&NSString::from_str(title));
                // SAFETY: `target` is kept alive for the process lifetime in
                // `NEW_WINDOW_TARGET`; `newWindow:` matches the one-argument
                // action-method signature AppKit expects (same as Task 5).
                unsafe {
                    item.setTarget(Some(target));
                    item.setAction(Some(sel!(newWindow:)));
                }
                menu.addItem(&item);
            }
        }
        // AppKit expects an autoreleased return from `applicationDockMenu:`;
        // `autorelease_return` hands off the retain count without an extra
        // retain/release round trip and without leaking on every Dock click.
        Retained::autorelease_return(menu)
    })
    .unwrap_or(ptr::null_mut())
}

// winit does not implement this delegate callback. A Dock click otherwise
// leaves a minimized window behind when another window is still visible.
extern "C-unwind" fn application_reopen_imp(
    _this: *mut AnyObject,
    _cmd: Sel,
    _app: *mut AnyObject,
    _has_visible_windows: Bool,
) -> Bool {
    std::panic::catch_unwind(|| {
        let Some(mtm) = MainThreadMarker::new() else {
            return Bool::YES;
        };
        let app = NSApplication::sharedApplication(mtm);
        for window in app.windows() {
            if window.isMiniaturized() {
                window.deminiaturize(None);
                window.makeKeyAndOrderFront(None);
                return Bool::NO;
            }
        }
        // Keep AppKit's default activation when nothing needs restoring.
        Bool::YES
    })
    .unwrap_or(Bool::YES)
}

// SAFETY: called only with winit's live NSApplicationDelegate class.
unsafe fn install_reopen_handler(class: &AnyClass) {
    let reopen = sel!(applicationShouldHandleReopen:hasVisibleWindows:);
    if class.instance_method(reopen).is_none() {
        // Objective-C BOOL is architecture-dependent on macOS.
        let types = std::ffi::CString::new(format!("{}@:@{}", Bool::ENCODING, Bool::ENCODING))
            .expect("Objective-C type encodings contain no NUL");
        // SAFETY: the callback matches this delegate selector's return,
        // receiver, selector, application argument, and BOOL argument.
        let imp = core::mem::transmute::<
            extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, Bool) -> Bool,
            objc2::runtime::Imp,
        >(application_reopen_imp);
        if !objc2_ffi::class_addMethod(
            class as *const AnyClass as *mut AnyClass,
            reopen,
            imp,
            types.as_ptr(),
        )
        .as_bool()
        {
            eprintln!("prismattyc-host: Dock reopen handler installation failed");
        }
    }
}

/// Injects `applicationDockMenu:` into winit's live `NSApplicationDelegate`
/// class so right-clicking the Dock tile shows "New Window" wired to the
/// same action target as File > New Window (Task 5's `NEW_WINDOW_TARGET`).
/// Also installs the Dock reopen callback to restore minimized windows.
///
/// Idempotent: checks `instance_method` first so calling this more than
/// once (e.g. across several `open_window` calls, defensively) does not
/// re-add the method. Callers should still only invoke this once, on the
/// first window (see `open_window`'s `self.windows.is_empty()` guard),
/// since the delegate only exists once winit has finished launching.
pub fn install_dock_menu() {
    let Some(mtm) = MainThreadMarker::new() else {
        eprintln!("prismattyc-host: dock menu: not main thread; skipping install");
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    // SAFETY: delegate exists after winit finished launching; main thread only.
    unsafe {
        let delegate: *mut AnyObject = msg_send![&app, delegate];
        if delegate.is_null() {
            eprintln!("prismattyc-host: dock menu: no delegate yet; skipping install");
            return;
        }
        let class = (*delegate).class();
        install_reopen_handler(class);
        let sel = sel!(applicationDockMenu:);
        if class.instance_method(sel).is_some() {
            // Already injected; do not add it a second time.
            return;
        }

        // Type encoding for `applicationDockMenu:`: returns `id` (`@`),
        // implicit `self` (`@`) and `_cmd` (`:`), one `id` argument (`@`).
        let types = c"@@:@";
        let imp: objc2::runtime::Imp = core::mem::transmute::<
            extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> *mut NSMenu,
            objc2::runtime::Imp,
        >(application_dock_menu_imp);
        let added = objc2_ffi::class_addMethod(
            class as *const AnyClass as *mut AnyClass,
            sel,
            imp,
            types.as_ptr(),
        );
        if added.as_bool() {
            eprintln!("prismattyc-host: dock menu installed");
        } else {
            eprintln!("prismattyc-host: dock menu: class_addMethod failed");
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn standard_menu_shortcuts_come_from_macos_menu_bindings() {
        use super::*;
        use crate::keybind::{ChordEntry, ContextValue, KeyContexts};
        let defaults = KeyMap::from_config_full(None, None, None, false, true).unwrap();
        let command = NSEventModifierFlags::Command;
        for (name, key, modifiers) in [
            ("undo", "z", command),
            ("redo", "z", command | NSEventModifierFlags::Shift),
            ("cut", "x", command),
            ("hide", "h", command),
            ("hide_others", "h", command | NSEventModifierFlags::Option),
            ("minimize", "m", command),
        ] {
            assert_eq!(
                menu_binding_shortcut(&defaults, name),
                (key.to_string(), modifiers),
                "{name}"
            );
        }
        let mut contexts = KeyContexts::new();
        contexts.insert(
            "macos_menu".into(),
            [
                (
                    "minimize".to_string(),
                    ContextValue::One(ChordEntry::Text("super+alt+m".into())),
                ),
                ("hide".to_string(), ContextValue::Many(vec![])),
            ]
            .into(),
        );
        let custom = KeyMap::from_config_full(None, Some(&contexts), None, false, true).unwrap();
        assert_eq!(
            menu_binding_shortcut(&custom, "minimize"),
            ("m".to_string(), command | NSEventModifierFlags::Option)
        );
        assert_eq!(
            menu_binding_shortcut(&custom, "hide"),
            (String::new(), NSEventModifierFlags::empty()),
            "an unbound item has no shortcut"
        );
    }

    #[test]
    fn configured_chord_becomes_native_equivalent() {
        use super::*;
        let chord = Chord::parse("ctrl+alt+shift+x").unwrap();
        let (key, modifiers) = key_equivalent(chord).unwrap();
        assert_eq!(key, "x");
        assert_eq!(
            modifiers,
            NSEventModifierFlags::Control
                | NSEventModifierFlags::Option
                | NSEventModifierFlags::Shift
        );
        let (key, modifiers) = key_equivalent(Chord::parse("super+shift+=").unwrap()).unwrap();
        assert_eq!(key, "=");
        assert_eq!(
            modifiers,
            NSEventModifierFlags::Command | NSEventModifierFlags::Shift
        );
    }

    #[test]
    fn function_and_navigation_shortcuts_keep_native_keys() {
        use super::*;
        let (key, modifiers) = key_equivalent(Chord::parse("ctrl+alt+f5").unwrap()).unwrap();
        assert_eq!(key, "\u{f708}");
        assert_eq!(
            modifiers,
            NSEventModifierFlags::Control | NSEventModifierFlags::Option
        );
        assert_eq!(
            key_equivalent(Chord::parse("super+delete").unwrap())
                .unwrap()
                .0,
            "\u{f728}"
        );
        assert_eq!(
            key_equivalent(Chord::parse("super+left").unwrap())
                .unwrap()
                .0,
            "\u{f702}"
        );
        assert_eq!(
            key_equivalent(Chord::parse("super+f24").unwrap())
                .unwrap()
                .0,
            "\u{f71b}"
        );
    }

    #[test]
    fn dock_menu_offers_new_window() {
        assert!(crate::macos_menu::dock_menu_titles().contains(&"New Window"));
    }

    #[test]
    fn settings_menu_item_routes_to_full_settings_with_cmd_comma() {
        use super::*;
        let settings_action = MENU_HOST_ACTIONS
            .iter()
            .find_map(|(title, action)| (*title == "Settings…").then_some(*action));
        assert_eq!(settings_action, Some(Action::FullSettings));
        let mac = KeyMap::from_config_with_platform(None, false, true).unwrap();
        let chord = mac
            .chords(Action::FullSettings)
            .first()
            .copied()
            .expect("macOS Cmd+, chord for FullSettings");
        assert_eq!(
            key_equivalent(chord),
            Some((",".to_string(), NSEventModifierFlags::Command))
        );
    }
}
