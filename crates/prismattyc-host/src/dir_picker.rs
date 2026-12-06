//! Go to directory: a searchable list of folders that opens a terminal in
//! the chosen one.
//!
//! The picker starts in the focused pane's working directory. For a pane run
//! by the pmux server that directory comes from the server
//! (`pmux dir list --pane`); for a pane the window runs itself it is the
//! directory its shell reported (OSC 7), else its program's directory. A
//! shell that reports another machine cannot be browsed here. Listings come
//! from `prismattyc_mux::dir_list` on a worker thread, and a result applies
//! only while it is the newest request.
//!
//! Enter opens a new tab in the highlighted folder; Alt+Enter splits the
//! focused pane there. The pane's own program is never typed into.

use std::path::{Path, PathBuf};
use std::sync::mpsc;

use prismattyc_mux::dir_list::{self, DirListError, DirListing};
use winit::keyboard::{Key, ModifiersState, NamedKey};

/// How the chosen folder opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OpenAs {
    Tab,
    Split,
}

/// The result of one key while the picker is open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    Consumed,
    Close,
    /// List this folder.
    Navigate(PathBuf),
    /// Open a terminal in this folder and close the picker.
    Open(PathBuf, OpenAs),
}

/// One row of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Row {
    /// The folder being listed.
    Here,
    Parent,
    /// `listing.entries[index]`.
    Entry(usize),
    /// A path typed into the query.
    Typed(PathBuf),
}

type Reply = (u64, Result<DirListing, DirListError>);

pub(crate) struct DirPicker {
    listing: Option<DirListing>,
    /// What is being listed, while a request is out.
    pending: Option<String>,
    error: Option<String>,
    pub(crate) query: String,
    pub(crate) selected: usize,
    pub(crate) scroll: usize,
    pub(crate) hidden: bool,
    generation: u64,
    sender: mpsc::Sender<Reply>,
    receiver: mpsc::Receiver<Reply>,
}

impl DirPicker {
    pub(crate) fn new() -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            listing: None,
            pending: None,
            error: None,
            query: String::new(),
            selected: 0,
            scroll: 0,
            hidden: false,
            generation: 0,
            sender,
            receiver,
        }
    }

    /// The folder being listed.
    pub(crate) fn current(&self) -> Option<&Path> {
        self.listing.as_ref().map(|listing| listing.path.as_path())
    }

    /// Start a new request; earlier replies are ignored from now on.
    fn begin(&mut self, what: String) -> (u64, mpsc::Sender<Reply>) {
        self.generation += 1;
        self.pending = Some(what);
        (self.generation, self.sender.clone())
    }

    /// Show a failure that needs no request, such as a remote shell.
    pub(crate) fn fail(&mut self, message: String) {
        self.generation += 1;
        self.pending = None;
        self.error = Some(message);
    }

    /// Apply finished replies. True when the picker changed.
    pub(crate) fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Ok((generation, result)) = self.receiver.try_recv() {
            if generation != self.generation {
                continue;
            }
            changed = true;
            self.pending = None;
            match result {
                Ok(listing) => {
                    self.listing = Some(listing);
                    self.error = None;
                    self.query.clear();
                    self.selected = 0;
                    self.scroll = 0;
                }
                Err(error) => self.error = Some(error.message),
            }
        }
        changed
    }

    /// The picker's state for a native driver's change lines: counts and
    /// flags only, never folder names.
    pub(crate) fn ui_state(&self) -> serde_json::Value {
        serde_json::json!({
            "rows": self.rows().len(),
            "selected": self.selected,
            "loading": self.pending.is_some(),
            "error": self.error.is_some(),
            "hidden": self.hidden,
            "depth": self.current().map_or(0, |path| path.components().count()),
        })
    }

    /// The status line under the query, if any.
    pub(crate) fn status(&self) -> Option<String> {
        if let Some(what) = &self.pending {
            return Some(format!("Listing {what}…"));
        }
        self.error.clone()
    }

    /// Rows for the current query: this folder and its parent first, then
    /// the folders whose names match.
    pub(crate) fn rows(&self) -> Vec<Row> {
        if let Some(path) = typed_path(&self.query) {
            return vec![Row::Typed(path)];
        }
        let Some(listing) = &self.listing else {
            return Vec::new();
        };
        let mut rows = Vec::new();
        if self.query.is_empty() {
            rows.push(Row::Here);
            if listing.parent.is_some() {
                rows.push(Row::Parent);
            }
            rows.extend((0..listing.entries.len()).map(Row::Entry));
            return rows;
        }
        let query = self.query.to_lowercase();
        let mut ranked: Vec<(u8, usize)> = listing
            .entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                rank(&entry.name.to_lowercase(), &query).map(|r| (r, index))
            })
            .collect();
        ranked.sort();
        rows.extend(ranked.into_iter().map(|(_, index)| Row::Entry(index)));
        rows
    }

    /// The folder a row stands for.
    pub(crate) fn target(&self, row: &Row) -> Option<PathBuf> {
        let listing = self.listing.as_ref();
        match row {
            Row::Here => listing.map(|listing| listing.path.clone()),
            Row::Parent => listing.and_then(|listing| listing.parent.clone()),
            Row::Entry(index) => listing.and_then(|listing| {
                listing
                    .entries
                    .get(*index)
                    .map(|entry| listing.path.join(&entry.name))
            }),
            Row::Typed(path) => Some(path.clone()),
        }
    }

    /// Name and description shown for a row.
    pub(crate) fn label(&self, row: &Row) -> (String, String) {
        match row {
            Row::Here => (".".into(), "this folder".into()),
            Row::Parent => ("..".into(), "parent folder".into()),
            Row::Entry(index) => {
                let entry = &self
                    .listing
                    .as_ref()
                    .expect("entry rows need a listing")
                    .entries[*index];
                let describe = match (entry.symlink, entry.hidden) {
                    (true, true) => "hidden link",
                    (true, false) => "link",
                    (false, true) => "hidden",
                    (false, false) => "",
                };
                (format!("{}/", entry.name), describe.into())
            }
            Row::Typed(path) => (display(path), "go to this folder".into()),
        }
    }

    /// The folder in the title: the home directory shown as `~`.
    pub(crate) fn title(&self) -> String {
        self.current().map(display).unwrap_or_default()
    }

    /// A note under the list when it was cut short.
    pub(crate) fn note(&self) -> Option<String> {
        let listing = self.listing.as_ref()?;
        let mut parts = Vec::new();
        if listing.truncated {
            parts.push(format!(
                "showing the first {} folders",
                listing.entries.len()
            ));
        }
        if listing.skipped > 0 {
            parts.push(format!(
                "{} with unreadable names left out",
                listing.skipped
            ));
        }
        (!parts.is_empty()).then(|| parts.join("; "))
    }

    /// Handle a key under the default keymap (tests).
    #[cfg(test)]
    pub(crate) fn key(&mut self, key: &Key, mods: ModifiersState) -> Verdict {
        use crate::keybind::{default_overlay_action, Context};
        let overlay = default_overlay_action(Context::DirPicker, key, mods);
        let text = default_overlay_action(Context::Text, key, mods);
        self.key_resolved(key, mods, (overlay, text))
    }

    /// Handle a key. `overlay` and `text` are the directory picker and
    /// text-field contexts' actions for it; other keys type into the query.
    pub(crate) fn key_resolved(
        &mut self,
        key: &Key,
        mods: ModifiersState,
        (overlay, text): (Option<&str>, Option<&str>),
    ) -> Verdict {
        let rows = self.rows();
        match overlay {
            Some("cancel") => return Verdict::Close,
            Some(how @ ("open" | "open_split")) => {
                let Some(target) = rows.get(self.selected).and_then(|row| self.target(row)) else {
                    return Verdict::Consumed;
                };
                if matches!(rows.get(self.selected), Some(Row::Typed(_))) {
                    return Verdict::Navigate(target);
                }
                let how = if how == "open_split" {
                    OpenAs::Split
                } else {
                    OpenAs::Tab
                };
                return Verdict::Open(target, how);
            }
            Some("into") => {
                return match rows.get(self.selected) {
                    Some(Row::Here) | None => Verdict::Consumed,
                    Some(row) => self
                        .target(row)
                        .map_or(Verdict::Consumed, Verdict::Navigate),
                }
            }
            Some("parent") if self.query.is_empty() => return self.parent(),
            Some("down") => return self.step(1, rows.len()),
            Some("up") => return self.step(-1, rows.len()),
            Some("page_down") => return self.step(crate::palette::PAGE_ROWS as isize, rows.len()),
            Some("page_up") => return self.step(-(crate::palette::PAGE_ROWS as isize), rows.len()),
            Some("first") => {
                self.selected = 0;
                return Verdict::Consumed;
            }
            Some("last") => {
                self.selected = rows.len().saturating_sub(1);
                return Verdict::Consumed;
            }
            // Command+Shift+. shows hidden folders, as in the macOS Finder.
            Some("toggle_hidden") => {
                self.hidden = !self.hidden;
                return self
                    .current()
                    .map(Path::to_path_buf)
                    .map_or(Verdict::Consumed, Verdict::Navigate);
            }
            Some(_) => return Verdict::Consumed,
            None => {}
        }
        if text == Some("delete_back") {
            return if self.query.pop().is_some() {
                self.selected = 0;
                self.scroll = 0;
                Verdict::Consumed
            } else {
                self.parent()
            };
        }
        // Everything else is typed text. Ctrl and Command never type.
        if mods.control_key() || mods.super_key() {
            return Verdict::Consumed;
        }
        match key {
            Key::Character(text) => {
                if text.chars().all(|c| !c.is_control()) {
                    self.query.push_str(text);
                    self.selected = 0;
                    self.scroll = 0;
                }
            }
            Key::Named(NamedKey::Space) => {
                self.query.push(' ');
                self.selected = 0;
            }
            _ => {}
        }
        Verdict::Consumed
    }

    /// Add pasted text to the query: its first line, without control
    /// characters, so a pasted path goes where a typed one would.
    pub(crate) fn paste(&mut self, text: &str) {
        let line = text
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("");
        self.query.extend(line.chars().filter(|c| !c.is_control()));
        self.selected = 0;
        self.scroll = 0;
    }

    fn parent(&self) -> Verdict {
        self.listing
            .as_ref()
            .and_then(|listing| listing.parent.clone())
            .map_or(Verdict::Consumed, Verdict::Navigate)
    }

    fn step(&mut self, by: isize, len: usize) -> Verdict {
        if len > 0 {
            let last = len as isize - 1;
            self.selected = (self.selected as isize + by).clamp(0, last) as usize;
        }
        Verdict::Consumed
    }
}

/// Prefix matches rank first, then a match anywhere, then the letters in
/// order. `None` when the name does not match.
fn rank(name: &str, query: &str) -> Option<u8> {
    if name.starts_with(query) {
        return Some(0);
    }
    if name.contains(query) {
        return Some(1);
    }
    let mut letters = name.chars();
    query
        .chars()
        .all(|wanted| letters.any(|c| c == wanted))
        .then_some(2)
}

/// A query that is a path: absolute, or starting with `~`.
fn typed_path(query: &str) -> Option<PathBuf> {
    let query = query.trim();
    if let Some(rest) = query.strip_prefix('~') {
        if rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\') {
            let home = PathBuf::from(prismattyc_mux::platform::home_dir()?);
            return Some(home.join(rest.trim_start_matches(['/', '\\'])));
        }
        return None;
    }
    let path = PathBuf::from(query);
    path.is_absolute().then_some(path)
}

/// A path for display, with the home directory as `~`.
pub(crate) fn display(path: &Path) -> String {
    if let Some(home) = prismattyc_mux::platform::home_dir().map(PathBuf::from) {
        if let Ok(rest) = path.strip_prefix(&home) {
            return if rest.as_os_str().is_empty() {
                "~".into()
            } else {
                format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display())
            };
        }
    }
    path.display().to_string()
}

/// A listing of `names` under `path`, for tests.
#[cfg(test)]
pub(crate) fn listing(path: &str, parent: Option<&str>, names: &[&str]) -> DirListing {
    DirListing {
        path: PathBuf::from(path),
        parent: parent.map(PathBuf::from),
        entries: names
            .iter()
            .map(|name| dir_list::DirEntry {
                name: (*name).into(),
                hidden: name.starts_with('.'),
                symlink: false,
            })
            .collect(),
        truncated: false,
        skipped: 0,
    }
}

/// A picker that has already received [`listing`], for tests.
#[cfg(test)]
pub(crate) fn loaded(path: &str, parent: Option<&str>, names: &[&str]) -> DirPicker {
    let mut picker = DirPicker::new();
    let (generation, sender) = picker.begin(path.into());
    sender
        .send((generation, Ok(listing(path, parent, names))))
        .unwrap();
    assert!(picker.poll());
    picker
}

// ---- the window's side -------------------------------------------------

use super::*;

/// Open the picker at the focused pane's working directory.
/// What the picker says for a pane whose server is too old to name its folder.
const SERVER_LACKS_PANE_DIRECTORY: &str =
    "The pmux server is older than this app, so it cannot say where this pane is. Update the pmux server to list its folders.";

/// Whether the server is known to lack pane directories. Before the probe has
/// asked, the picker asks the server as before.
fn lacks_pane_directory(compat: Option<&prismattyc_mux::compat::ServerCompat>) -> bool {
    compat.is_some_and(|compat| !compat.has(prismattyc_mux::compat::PANE_DIRECTORY))
}

pub(super) fn open(host: &mut HostState) {
    let mut picker = DirPicker::new();
    let focused = host.mux.focused_id();
    if host.mux.remote_pane_id(focused).is_some()
        && lacks_pane_directory(host.server_compat.as_ref())
    {
        // An older server cannot say where its panes are; say so at once
        // instead of waiting for an answer that never comes.
        picker.fail(SERVER_LACKS_PANE_DIRECTORY.into());
    } else if let Some(pane) = host.mux.remote_pane_id(focused) {
        // A pane the pmux server runs: ask the server where it is.
        let (generation, sender) = picker.begin("this pane's folder".into());
        let hidden = picker.hidden;
        let wake = host.ui_wake.clone();
        let command = pmux_capture_command();
        std::thread::spawn(move || {
            let _ = sender.send((generation, pane_listing(command, pane, hidden)));
            wake();
        });
    } else if let Some(other) = host
        .emulator
        .cwd_host()
        .filter(|host_name| !dir_list::is_this_host(host_name))
    {
        picker.fail(format!(
            "This pane's shell is on {other}. Its folders can only be listed on that machine."
        ));
    } else {
        let start = host
            .cwd_for_split()
            .or_else(|| prismattyc_mux::platform::home_dir().map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("/"));
        request(host, &mut picker, start);
    }
    host.palette = None;
    host.space_picker = None;
    host.palette_layout = None;
    host.dir_picker = Some(picker);
    host.window.set_title("Go to directory");
    host.window.request_redraw();
}

/// `pmux dir list --pane ID` against this window's pmux server.
fn pane_listing(
    mut command: std::process::Command,
    pane: u64,
    hidden: bool,
) -> Result<DirListing, DirListError> {
    let unavailable =
        |message: String| DirListError::new(dir_list::DirListErrorKind::NoServer, message);
    command.args(["dir", "list", "--pane", &pane.to_string()]);
    if hidden {
        command.arg("--hidden");
    }
    command.stdin(std::process::Stdio::null());
    let output = prismattyc_process::spawn(&mut command)
        .and_then(std::process::Child::wait_with_output)
        .map_err(|error| unavailable(format!("could not run pmux: {error}")))?;
    if !output.status.success() {
        return Err(unavailable(
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        ));
    }
    dir_list::parse_reply(&output.stdout)
}

/// List `path` on a worker thread.
fn request(host: &HostState, picker: &mut DirPicker, path: PathBuf) {
    let (generation, sender) = picker.begin(display(&path));
    let hidden = picker.hidden;
    let wake = host.ui_wake.clone();
    std::thread::spawn(move || {
        let _ = sender.send((generation, dir_list::list_dir(&path, hidden)));
        wake();
    });
}

/// Apply finished listings.
pub(super) fn poll(host: &mut HostState) {
    if host.dir_picker.as_mut().is_some_and(DirPicker::poll) {
        host.window.request_redraw();
    }
}

/// Handle a key while the picker is open. False when it is closed.
pub(super) fn handle_key(host: &mut HostState, event: &winit::event::KeyEvent) -> bool {
    if host.dir_picker.is_none() {
        return false;
    }
    if event.state != winit::event::ElementState::Pressed {
        return true;
    }
    let modifiers = host.modifiers;
    let overlay = overlay_action(host, keybind::Context::DirPicker, event);
    let text = text_action(host, event);
    if overlay.is_none() && text == Some("paste") {
        if host.clipboard.is_none() {
            host.clipboard = crate::clipboard_open::open().ok();
        }
        if let Some(text) = host.clipboard.as_mut().and_then(|c| c.get_text().ok()) {
            host.dir_picker
                .as_mut()
                .expect("picker is open")
                .paste(&text);
            host.window.request_redraw();
        }
        return true;
    }
    let typed = palette::typed_character_key(
        &overlay_key(event),
        &event.logical_key,
        event.text.as_deref(),
        host.modifiers,
    );
    resolve(host, &typed, modifiers, (overlay, text));
    true
}

/// Run a key the keymap already resolved through the picker, and act on it.
fn resolve(
    host: &mut HostState,
    key: &Key,
    modifiers: ModifiersState,
    actions: (Option<&str>, Option<&str>),
) {
    let verdict = host
        .dir_picker
        .as_mut()
        .expect("picker is open")
        .key_resolved(key, modifiers, actions);
    apply(host, verdict);
}

/// A named key pressed in the open picker, through the window's keymap as
/// [`handle_key`] resolves it (tests that cannot build a key event).
#[cfg(all(test, target_os = "linux"))]
pub(super) fn press(host: &mut HostState, key: Key, physical: winit::keyboard::PhysicalKey) {
    let action = |context| {
        keybind::overlay_action(
            &host.keymap,
            context,
            &key,
            physical,
            host.modifiers,
            keybind::Facts::default(),
        )
    };
    let actions = (
        action(keybind::Context::DirPicker),
        action(keybind::Context::Text),
    );
    let modifiers = host.modifiers;
    resolve(host, &key, modifiers, actions);
}

/// A click on a row opens that folder in a new tab, as Enter does.
pub(super) fn click(host: &mut HostState, x: usize, y: usize) {
    let Some(PalettePointerTarget::Row(row)) = host
        .palette_layout
        .as_ref()
        .and_then(|layout| palette_pointer_hit(layout, x, y))
    else {
        return;
    };
    let Some(picker) = host.dir_picker.as_mut() else {
        return;
    };
    picker.selected = row;
    let verdict = picker.key_resolved(
        &Key::Dead(None),
        ModifiersState::empty(),
        (Some("open"), None),
    );
    apply(host, verdict);
}

fn apply(host: &mut HostState, verdict: Verdict) {
    match verdict {
        Verdict::Consumed => {}
        Verdict::Close => close(host),
        Verdict::Navigate(path) => {
            let mut picker = host.dir_picker.take().expect("picker is open");
            request(host, &mut picker, path);
            host.dir_picker = Some(picker);
        }
        Verdict::Open(path, how) => {
            close(host);
            let axis = match how {
                OpenAs::Tab => None,
                OpenAs::Split => Some(prismattyc_mux::Axis::Horizontal),
            };
            if let Err(error) = session_prompt::create_in(host, axis, &path) {
                rail_error_toast(
                    host,
                    &format!(" Could not open a terminal in {}: {error} ", display(&path)),
                );
            }
        }
    }
    host.window.request_redraw();
}

fn close(host: &mut HostState) {
    host.dir_picker = None;
    host.palette_layout = None;
    host.window
        .set_title(&window_title(&host.mux, show_tab_strip(host)));
}

/// The rows and frame text to paint, as `(rows, query, header, footer)`.
pub(super) fn frame_rows(picker: &DirPicker) -> (Vec<PaletteRow>, String, String) {
    let rows = picker
        .rows()
        .iter()
        .map(|row| {
            let (name, describe) = picker.label(row);
            PaletteRow::plain(name, describe, String::new())
        })
        .collect();
    let query = picker.status().unwrap_or_else(|| picker.query.clone());
    let subtitle = picker.note().unwrap_or_default();
    (rows, query, subtitle)
}

/// Footer hints.
pub(super) const FOOTER: &str =
    "Enter new tab · Alt+Enter split · Tab open folder · Backspace up · Esc close";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remapped_dir_picker_keys_act_and_the_old_keys_do_not() {
        use crate::keybind::{action_in, keymap_from_contexts, Context};
        let keymap = keymap_from_contexts(
            "[key_contexts.dir_picker]\nopen_split = \"ctrl+enter\"\nopen = \"enter\"\n",
        );
        let mut picker = loaded("/work", Some("/"), &["app", "docs"]);
        picker.selected = 1;
        let press = |picker: &mut DirPicker, key: Key, mods: ModifiersState| {
            let overlay = action_in(&keymap, Context::DirPicker, &key, mods);
            let text = action_in(&keymap, Context::Text, &key, mods);
            picker.key_resolved(&key, mods, (overlay, text))
        };
        let enter = Key::Named(NamedKey::Enter);
        assert!(matches!(
            press(&mut picker, enter.clone(), ModifiersState::CONTROL),
            Verdict::Open(_, OpenAs::Split)
        ));
        assert!(
            matches!(
                press(&mut picker, enter.clone(), ModifiersState::ALT),
                Verdict::Consumed
            ),
            "Alt+Enter no longer splits"
        );
        assert!(matches!(
            press(&mut picker, enter, ModifiersState::empty()),
            Verdict::Open(_, OpenAs::Tab)
        ));
    }

    fn key(name: NamedKey) -> Key {
        Key::Named(name)
    }

    fn typed(picker: &mut DirPicker, text: &str) {
        for c in text.chars() {
            picker.key(
                &Key::Character(c.to_string().into()),
                ModifiersState::empty(),
            );
        }
    }

    #[test]
    fn an_empty_query_lists_this_folder_its_parent_and_its_folders() {
        let picker = loaded("/work", Some("/"), &["app", "docs"]);
        assert_eq!(
            picker.rows(),
            [Row::Here, Row::Parent, Row::Entry(0), Row::Entry(1)]
        );
        assert_eq!(picker.label(&Row::Entry(0)).0, "app/");
        assert_eq!(
            picker.target(&Row::Entry(1)),
            Some(PathBuf::from("/work/docs"))
        );
        let root = loaded("/", None, &["work"]);
        assert_eq!(
            root.rows(),
            [Row::Here, Row::Entry(0)],
            "the root has no parent row"
        );
    }

    #[test]
    fn typing_filters_with_prefix_matches_first() {
        let mut picker = loaded(
            "/src",
            Some("/"),
            &["app-server", "my_app", "apple", "docs", "a-p-x"],
        );
        typed(&mut picker, "ap");
        let names: Vec<String> = picker
            .rows()
            .iter()
            .map(|row| picker.label(row).0)
            .collect();
        assert_eq!(names, ["app-server/", "apple/", "my_app/", "a-p-x/"]);
        typed(&mut picker, "_");
        assert!(picker.rows().is_empty(), "the shifted underscore is kept");
    }

    #[test]
    fn enter_opens_a_tab_alt_enter_a_split_and_tab_descends() {
        let mut picker = loaded("/work", Some("/"), &["app", "docs"]);
        assert_eq!(
            picker.key(&key(NamedKey::Enter), ModifiersState::empty()),
            Verdict::Open(PathBuf::from("/work"), OpenAs::Tab),
            "the first row is this folder"
        );
        typed(&mut picker, "doc");
        assert_eq!(
            picker.key(&key(NamedKey::Enter), ModifiersState::ALT),
            Verdict::Open(PathBuf::from("/work/docs"), OpenAs::Split)
        );
        assert_eq!(
            picker.key(&key(NamedKey::Tab), ModifiersState::empty()),
            Verdict::Navigate(PathBuf::from("/work/docs"))
        );
    }

    #[test]
    fn backspace_edits_the_query_then_goes_up() {
        let mut picker = loaded("/work/app", Some("/work"), &["src"]);
        typed(&mut picker, "s");
        assert_eq!(
            picker.key(&key(NamedKey::Backspace), ModifiersState::empty()),
            Verdict::Consumed
        );
        assert!(picker.query.is_empty());
        assert_eq!(
            picker.key(&key(NamedKey::Backspace), ModifiersState::empty()),
            Verdict::Navigate(PathBuf::from("/work"))
        );
        assert_eq!(
            picker.key(&key(NamedKey::ArrowLeft), ModifiersState::empty()),
            Verdict::Navigate(PathBuf::from("/work"))
        );
    }

    #[test]
    fn arrows_move_within_the_rows() {
        let mut picker = loaded("/w", Some("/"), &["a", "b"]);
        for _ in 0..10 {
            picker.key(&key(NamedKey::ArrowDown), ModifiersState::empty());
        }
        assert_eq!(picker.selected, 3, "stops at the last row");
        picker.key(&key(NamedKey::Home), ModifiersState::empty());
        picker.key(&key(NamedKey::ArrowUp), ModifiersState::empty());
        assert_eq!(picker.selected, 0);
    }

    #[cfg(unix)]
    #[test]
    fn a_typed_absolute_path_is_one_row_that_navigates() {
        let mut picker = loaded("/w", Some("/"), &["a"]);
        typed(&mut picker, "/tmp");
        assert_eq!(picker.rows(), [Row::Typed(PathBuf::from("/tmp"))]);
        assert_eq!(
            picker.key(&key(NamedKey::Enter), ModifiersState::empty()),
            Verdict::Navigate(PathBuf::from("/tmp"))
        );
    }

    #[test]
    fn command_shift_dot_toggles_hidden_folders_and_relists() {
        let mut picker = loaded("/w", Some("/"), &["a"]);
        let toggle = Key::Character(".".into());
        assert_eq!(
            picker.key(&toggle, ModifiersState::SUPER | ModifiersState::SHIFT),
            Verdict::Navigate(PathBuf::from("/w"))
        );
        assert!(picker.hidden);
        assert!(picker.query.is_empty(), "the shortcut is not typed");
    }

    #[test]
    fn only_the_newest_reply_applies() {
        let mut picker = loaded("/old", Some("/"), &["x"]);
        let (stale, stale_sender) = picker.begin("/slow".into());
        let (current, sender) = picker.begin("/fast".into());
        sender
            .send((current, Ok(listing("/fast", Some("/"), &["y"]))))
            .unwrap();
        stale_sender
            .send((stale, Ok(listing("/slow", Some("/"), &["z"]))))
            .unwrap();
        assert!(picker.poll());
        assert_eq!(picker.current(), Some(Path::new("/fast")));
        assert_eq!(picker.status(), None);
    }

    #[test]
    fn a_failed_listing_keeps_the_last_folder_and_says_why() {
        let mut picker = loaded("/w", Some("/"), &["a"]);
        let (generation, sender) = picker.begin("/locked".into());
        assert_eq!(picker.status().as_deref(), Some("Listing /locked…"));
        sender
            .send((
                generation,
                Err(DirListError::new(
                    dir_list::DirListErrorKind::PermissionDenied,
                    "/locked: permission denied",
                )),
            ))
            .unwrap();
        picker.poll();
        assert_eq!(picker.current(), Some(Path::new("/w")));
        assert_eq!(
            picker.status().as_deref(),
            Some("/locked: permission denied")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_pasted_path_is_its_first_line_and_goes_there() {
        let mut picker = loaded("/w", Some("/"), &["a"]);
        picker.paste("  /tmp\u{7}\nsecond line\n");
        assert_eq!(picker.query, "/tmp");
        assert_eq!(picker.rows(), [Row::Typed(PathBuf::from("/tmp"))]);
        assert_eq!(
            picker.key(&key(NamedKey::Enter), ModifiersState::empty()),
            Verdict::Navigate(PathBuf::from("/tmp"))
        );
    }

    #[test]
    fn rank_orders_prefix_contains_and_letters_in_order() {
        assert_eq!(rank("apple", "ap"), Some(0));
        assert_eq!(rank("my_app", "ap"), Some(1));
        assert_eq!(rank("a-p-x", "ap"), Some(2));
        assert_eq!(rank("docs", "ap"), None);
    }

    #[test]
    fn an_older_server_turns_off_pane_folders_without_waiting_for_it() {
        let older = prismattyc_mux::compat::ServerCompat::Compatible {
            package_version: Some("0.3.83".into()),
            features: Default::default(),
        };
        assert!(lacks_pane_directory(Some(&older)));
        assert!(
            !lacks_pane_directory(None),
            "before the probe asks, the picker asks the server"
        );
        let current = prismattyc_mux::compat::ServerCompat::Compatible {
            package_version: Some("9.9.9".into()),
            features: [prismattyc_mux::compat::PANE_DIRECTORY.to_string()].into(),
        };
        assert!(!lacks_pane_directory(Some(&current)));
        let mut picker = DirPicker::new();
        picker.fail(SERVER_LACKS_PANE_DIRECTORY.into());
        assert!(SERVER_LACKS_PANE_DIRECTORY.contains("Update the pmux server"));
    }
}
