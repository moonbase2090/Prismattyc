// SPDX-License-Identifier: MIT
//! Every key context has a handler, and every action in it is handled.
//!
//! The desktop app resolves a key to an action name, then its handler acts
//! on that name. An action in a context table that no handler matches would
//! be a binding that does nothing. This test names the handler items for
//! each context (the `match` has no wildcard, so a new context cannot skip
//! it) and checks that each action name appears as a string in their code.

use prismattyc_keys::Context;
use std::path::{Path, PathBuf};

/// Source files and the functions or constants in them that act on a
/// context's action names, relative to the desktop app's `src`.
fn handlers(context: Context) -> &'static [(&'static str, &'static str)] {
    match context {
        Context::Terminal => &[
            ("main.rs", "handle_selection_key"),
            ("main.rs", "extend_motion"),
            ("main.rs", "find_key_try_open"),
            ("main.rs", "line_edit_bytes"),
            ("window_events.rs", "key_to_binding"),
        ],
        Context::MacosMenu => &[("macos_menu.rs", "MENU_ITEM_BINDINGS")],
        Context::Palette => &[("palette.rs", "key_resolved")],
        Context::Menu => &[
            ("palette.rs", "key_resolved"),
            ("main.rs", "escape_dismisses_overlay"),
        ],
        Context::Picker => &[("palette.rs", "key_resolved")],
        Context::ThemePicker => &[("main.rs", "handle_theme_picker_key")],
        Context::DirPicker => &[
            ("dir_picker.rs", "key_resolved"),
            ("dir_picker.rs", "handle_key"),
        ],
        Context::Overview => &[("tab_overview.rs", "key_resolved")],
        Context::Find => &[("main.rs", "find_key_while_open")],
        Context::Dialog => &[("restart_modal.rs", "act")],
        Context::Transparency => &[("main.rs", "transparency_key_input")],
        Context::Prompt => &[("session_prompt.rs", "dispatch_resolved")],
        Context::Restore => &[("restore_prompt.rs", "act")],
        Context::Splash => &[("splash.rs", "action_for")],
        Context::Card => &[("server_state.rs", "card_key")],
        Context::Placeholder => &[("main.rs", "handle_placeholder_key")],
        Context::Caption => &[("window_events.rs", "key_to_open_overlay")],
        Context::Text => &[
            ("palette.rs", "key_resolved"),
            ("dir_picker.rs", "key_resolved"),
            ("dir_picker.rs", "handle_key"),
            ("tab_overview.rs", "key_resolved"),
            ("session_prompt.rs", "dispatch_resolved"),
            ("settings/mod.rs", "editor_key"),
            ("settings/mod.rs", "input_key_resolved"),
            ("main.rs", "find_key_while_open"),
            ("main.rs", "handle_rename_key"),
            ("main.rs", "space_rail_key_resolved"),
            ("main.rs", "handle_space_name_key"),
        ],
        Context::Rail => &[
            ("main.rs", "space_rail_key_resolved"),
            ("main.rs", "handle_space_name_key"),
            ("main.rs", "window_event"),
        ],
        Context::Rename => &[("main.rs", "handle_rename_key")],
        Context::Settings => &[
            ("settings/mod.rs", "key_resolved"),
            ("settings/mod.rs", "editor_key"),
        ],
        Context::SpaceField => &[("space_panel.rs", "input_key_resolved")],
        Context::Pointer => &[
            ("keybind.rs", "takes_mouse"),
            ("main.rs", "handle_pane_handle_press"),
            ("window_events.rs", "button_to_pane"),
        ],
    }
}

fn host_src() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../prismattyc-host/src")
}

/// Skip a string, char literal or comment starting at `i`, returning the
/// index after it, or None when `i` starts none of them.
fn skip_literal(bytes: &[u8], i: usize) -> Option<usize> {
    let b = bytes[i];
    let next = bytes.get(i + 1).copied();
    if b == b'/' && next == Some(b'/') {
        return Some(
            bytes[i..]
                .iter()
                .position(|&c| c == b'\n')
                .map_or(bytes.len(), |n| i + n),
        );
    }
    if b == b'/' && next == Some(b'*') {
        let end = bytes[i + 2..].windows(2).position(|w| w == b"*/");
        return Some(end.map_or(bytes.len(), |n| i + 2 + n + 2));
    }
    if b == b'r' && matches!(next, Some(b'"') | Some(b'#')) {
        let hashes = bytes[i + 1..].iter().take_while(|&&c| c == b'#').count();
        if bytes.get(i + 1 + hashes) == Some(&b'"') {
            let close: Vec<u8> = std::iter::once(b'"')
                .chain(std::iter::repeat_n(b'#', hashes))
                .collect();
            let start = i + 2 + hashes;
            let end = bytes[start..].windows(close.len()).position(|w| w == close);
            return Some(end.map_or(bytes.len(), |n| start + n + close.len()));
        }
    }
    if b == b'"' {
        let mut j = i + 1;
        while j < bytes.len() && bytes[j] != b'"' {
            j += if bytes[j] == b'\\' { 2 } else { 1 };
        }
        return Some(j + 1);
    }
    if b == b'\'' {
        // A char literal ('{', '\n'); a lifetime has no closing quote soon.
        let j = if next == Some(b'\\') { i + 3 } else { i + 2 };
        if bytes.get(j) == Some(&b'\'') {
            return Some(j + 1);
        }
        if next == Some(b'\\') {
            let close = bytes[i + 2..].iter().take(10).position(|&c| c == b'\'');
            if let Some(n) = close {
                return Some(i + 2 + n + 1);
            }
        }
    }
    None
}

/// The source of every item named `name` in `source`: a function's body,
/// or a constant's value.
fn items(source: &str, name: &str) -> Vec<String> {
    let bytes = source.as_bytes();
    let mut out = Vec::new();
    for keyword in ["fn ", "const ", "static "] {
        let needle = format!("{keyword}{name}");
        let mut from = 0;
        while let Some(found) = source[from..].find(&needle) {
            let start = from + found;
            from = start + needle.len();
            let after = bytes.get(from).copied();
            let boundary = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
            if !boundary || !matches!(after, Some(b'(') | Some(b'<') | Some(b':')) {
                continue;
            }
            // A function body opens at its first brace; a constant ends at
            // its semicolon. Count brackets outside literals.
            let function = keyword == "fn ";
            let mut depth = 0i32;
            let mut i = from;
            let mut opened = None;
            while i < bytes.len() {
                if let Some(next) = skip_literal(bytes, i) {
                    i = next;
                    continue;
                }
                match bytes[i] {
                    b'{' | b'[' | b'(' => {
                        if function && bytes[i] == b'{' && opened.is_none() && depth == 0 {
                            opened = Some(i);
                        }
                        depth += 1;
                    }
                    b'}' | b']' | b')' => {
                        depth -= 1;
                        if function && opened.is_some() && depth == 0 {
                            out.push(source[start..=i].to_string());
                            break;
                        }
                    }
                    b';' if !function && depth == 0 => {
                        out.push(source[start..=i].to_string());
                        break;
                    }
                    b';' if function && opened.is_none() && depth == 0 => break,
                    _ => {}
                }
                i += 1;
            }
        }
    }
    out
}

#[test]
fn every_context_action_is_handled() {
    let mut missing = Vec::new();
    for context in Context::ALL {
        let mut code = String::new();
        for (file, name) in handlers(context) {
            let source = std::fs::read_to_string(host_src().join(file))
                .unwrap_or_else(|e| panic!("read {file}: {e}"));
            let found = items(&source, name);
            assert!(!found.is_empty(), "{context}: no item {name} in {file}");
            code.extend(found);
        }
        for action in context.actions() {
            if !code.contains(&format!("\"{}\"", action.name)) {
                missing.push(format!("{context}.{}", action.name));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "actions no handler acts on; handle them or name their handler:\n{}",
        missing.join("\n")
    );
}

#[test]
fn the_item_finder_reads_bodies_and_constants_and_skips_literals() {
    let source = r#"
fn other() { let _ = "run"; }
fn handler(x: &str) -> bool {
    let brace = '{';
    let text = "} still in the string";
    // } a comment
    matches!(x, "up" | "down")
}
const TABLE: &[(&str, &str)] = &[("a", "undo"), ("b", "redo")];
"#;
    let bodies = items(source, "handler");
    assert_eq!(bodies.len(), 1);
    assert!(bodies[0].contains("\"down\"") && !bodies[0].contains("\"run\""));
    let table = items(source, "TABLE");
    assert!(table[0].contains("\"redo\""));
    assert!(items(source, "hand").is_empty(), "a prefix is not a name");
}
