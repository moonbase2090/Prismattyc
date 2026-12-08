// SPDX-License-Identifier: MIT
//! Complete native settings state. Rendering and input use the same real rows.

mod controls;
mod fonts;
mod plugins;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};

use anyhow::{Context, Result};
use winit::keyboard::{Key, ModifiersState, NamedKey};

use crate::config;
use crate::config_document::{Change, Destination, Edit};
use crate::palette::{PaletteDetail, PalettePreview, PaletteRow, RowControl, StatusTone};
use crate::server_state::{CardAction, ServerState};
use controls::{Control, Kind, Section};

#[derive(Clone, Debug)]
enum Focus {
    Sections,
    Rows(usize),
    Editing(Editor),
}

#[derive(Clone, Debug)]
struct Editor {
    control: usize,
    base: toml::Value,
    remote_before: Vec<Destination>,
    draft: Draft,
    cursor: EditorFocus,
}

#[derive(Clone, Debug)]
enum Draft {
    Fields(Vec<toml::Value>),
    Strings(Vec<String>),
    Ansi(Vec<String>),
    Remote(Vec<Destination>),
    Font(Option<String>),
    Theme(String),
    Binding(Vec<String>),
}

#[derive(Clone, Debug)]
enum EditorFocus {
    Row(usize),
    Text {
        row: usize,
        text: String,
        caret: usize,
        select_all: bool,
    },
    Capture {
        row: usize,
        /// Why the last key was not bound, shown in place of the prompt.
        refused: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Command {
    Field(usize),
    Add,
    Remove(usize),
    Earlier(usize),
    Later(usize),
    RemoteField(usize, usize),
    Font(Option<String>),
    Theme(String),
    Custom,
    Save,
    Reset,
    ResetAll,
    Reload,
    Cancel,
}

struct EditorRow {
    label: String,
    detail: String,
    command: Command,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum InputResult {
    Consumed,
    Close,
    OpenConfig,
    Paste,
}

const OPEN_CONFIG_LABEL: &str = "Open config.toml in editor";

enum StopConfirmation {
    Counting(Receiver<Option<usize>>),
    Ready(usize),
}

pub(super) struct Panel {
    plugins: plugins::Page,
    path: PathBuf,
    wake: crate::mux::Wake,
    document: toml_edit::DocumentMut,
    values: toml::Value,
    config: config::ConfigFile,
    controls: Vec<Control>,
    section: usize,
    query: String,
    search_row: usize,
    remembered: Vec<usize>,
    focus: Focus,
    pending: Option<Receiver<std::result::Result<crate::config_document::Receipt, String>>>,
    font_scan: Option<Receiver<Vec<fonts::Choice>>>,
    fonts_loaded: bool,
    refresh_pending: bool,
    font_choices: Vec<fonts::Choice>,
    notice: String,
    effective_font: String,
    server: ServerState,
    server_busy: bool,
    server_socket: Option<PathBuf>,
    server_request: Option<CardAction>,
    open_config_requested: bool,
    stop_confirmation: Option<StopConfirmation>,
    /// Live (sessions, Spaces) from the host's snapshot cache while the
    /// server runs. `None` hides the counts.
    live: Option<(usize, usize)>,
    pub scroll: usize,
}

impl Panel {
    pub fn open(path: &Path) -> Result<Self> {
        let raw = match std::fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error).context("read settings"),
        };
        Ok(Self {
            plugins: plugins::Page::new(),
            path: path.to_path_buf(),
            wake: std::sync::Arc::new(|| {}),
            document: raw.parse()?,
            values: raw.parse()?,
            config: config::parse(&raw, path)?,
            controls: controls::catalog(),
            section: 0,
            query: String::new(),
            search_row: 0,
            remembered: vec![0; Section::ALL.len()],
            focus: Focus::Sections,
            pending: None,
            font_scan: None,
            fonts_loaded: false,
            refresh_pending: false,
            font_choices: fonts::bundled(),
            notice: String::new(),
            effective_font: String::new(),
            server: ServerState::Running,
            server_busy: false,
            server_socket: None,
            server_request: None,
            open_config_requested: false,
            stop_confirmation: None,
            live: None,
            scroll: 0,
        })
    }

    /// The longest built-in setting or section label. The label column is sized to it
    /// for every section, so switching sections never moves the column or the panel;
    /// a longer label, such as a plug-in name, ends in an ellipsis.
    pub fn widest_label() -> &'static str {
        static WIDEST: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        WIDEST.get_or_init(|| {
            controls::catalog()
                .into_iter()
                .map(|control| control.label)
                .chain(
                    Section::ALL
                        .iter()
                        .map(|section| section.label().to_owned()),
                )
                .chain(std::iter::once(OPEN_CONFIG_LABEL.to_owned()))
                .max_by_key(|label| crate::raster::text_cells(label))
                .unwrap_or_default()
        })
    }

    /// How the host lays the panel out: fixed height, a window-wide panel, and a label
    /// column sized to [`Self::widest_label`] in every section.
    pub fn layout_mode() -> crate::raster::PaletteLayoutMode {
        crate::raster::PaletteLayoutMode::FixedPanel {
            widest_label: Self::widest_label(),
        }
    }

    /// Live search query for the top query bar (hidden while a sub-editor is open).
    pub fn query(&self) -> Option<&str> {
        (!matches!(self.focus, Focus::Editing(_))).then_some(self.query.as_str())
    }

    /// Whether the top search query bar is active.
    pub fn query_focused(&self) -> bool {
        !matches!(self.focus, Focus::Editing(_))
    }

    /// Persistent section tabs for the top chip bar (hidden while a sub-editor is open).
    pub fn section_chips(&self) -> Option<(&'static [&'static str], usize)> {
        (!matches!(self.focus, Focus::Editing(_))).then_some((Section::chip_labels(), self.section))
    }

    /// Jump directly to a section tab in one step.
    pub fn select_section(&mut self, section: usize) {
        self.section = section.min(Section::ALL.len().saturating_sub(1));
        self.query.clear();
        self.scroll = 0;
        self.stop_confirmation = None;
        self.focus = Focus::Sections;
        if Section::ALL[self.section] == Section::Plugins {
            self.plugins.enter();
        }
    }

    fn is_searching(&self) -> bool {
        !self.query.trim().is_empty()
    }

    fn restore_row_focus(&self) -> Focus {
        if self.is_searching() {
            let count = self.row_count();
            if count == 0 {
                Focus::Sections
            } else {
                Focus::Rows(self.search_row.min(count.saturating_sub(1)))
            }
        } else {
            Focus::Rows(self.remembered[self.section])
        }
    }

    fn search_indices(&self) -> Vec<usize> {
        let terms: Vec<String> = self
            .query
            .split_whitespace()
            .map(str::to_ascii_lowercase)
            .collect();
        if terms.is_empty() {
            return Vec::new();
        }
        self.controls
            .iter()
            .enumerate()
            .filter(|(_, control)| {
                let label = control.label.to_ascii_lowercase();
                let key = control.key().to_ascii_lowercase();
                let section = control.section.label().to_ascii_lowercase();
                let help = control.help.to_ascii_lowercase();
                let binding = match &control.kind {
                    Kind::Binding(action) => Some((
                        action.name().to_ascii_lowercase(),
                        action.title().to_ascii_lowercase(),
                        action.describe().to_ascii_lowercase(),
                    )),
                    _ => None,
                };
                terms.iter().all(|term| {
                    label.contains(term)
                        || key.contains(term)
                        || section.contains(term)
                        || help.contains(term)
                        || binding.as_ref().is_some_and(|(name, title, desc)| {
                            name.contains(term) || title.contains(term) || desc.contains(term)
                        })
                })
            })
            .map(|(index, _)| index)
            .collect()
    }

    fn indices(&self) -> Vec<usize> {
        self.controls
            .iter()
            .enumerate()
            .filter(|(_, row)| row.section == Section::ALL[self.section])
            .map(|(index, _)| index)
            .collect()
    }

    fn server_action(&self) -> Option<CardAction> {
        if self.server_busy {
            return None;
        }
        match self.server {
            ServerState::Running => Some(CardAction::Stop),
            ServerState::Stopped { .. } | ServerState::Failed(_) => Some(CardAction::Start),
            // Stop saves every session first, with requests of this app's
            // generation, which a server of another generation refuses.
            ServerState::Starting | ServerState::Incompatible { .. } => None,
        }
    }

    fn mux_action(&self) -> Option<CardAction> {
        (Section::ALL[self.section] == Section::Mux)
            .then(|| self.server_action())
            .flatten()
    }

    fn control_offset(&self) -> usize {
        usize::from(self.mux_action().is_some())
    }

    fn control_at(&self, row: usize) -> Option<usize> {
        if self.is_searching() {
            return self.search_indices().get(row).copied();
        }
        self.indices()
            .get(row.checked_sub(self.control_offset())?)
            .copied()
    }

    fn open_config_row(&self) -> Option<usize> {
        (Section::ALL[self.section] != Section::Plugins)
            .then(|| self.indices().len() + self.control_offset())
    }

    fn row_count(&self) -> usize {
        if self.is_searching() {
            self.search_indices().len()
        } else if Section::ALL[self.section] == Section::Plugins {
            self.plugins.action_count()
        } else {
            self.indices().len() + self.control_offset() + 1
        }
    }

    pub fn take_open_config_request(&mut self) -> bool {
        std::mem::take(&mut self.open_config_requested)
    }

    fn server_rows(&self, rows: &mut Vec<PaletteRow>) {
        let (badge, tone) = match self.server {
            ServerState::Running => ("Running", StatusTone::Good),
            ServerState::Starting => ("Starting", StatusTone::Notice),
            ServerState::Stopped { .. } => ("Stopped", StatusTone::Notice),
            ServerState::Failed(_) => ("Failed", StatusTone::Failed),
            ServerState::Incompatible { .. } => ("Needs update", StatusTone::Failed),
        };
        let status = match (&self.server, self.live) {
            _ if self.server_busy => "Update or restart in progress".to_owned(),
            (ServerState::Failed(message), _) => message.lines().next().unwrap_or("").to_owned(),
            (
                ServerState::Incompatible {
                    server_generation, ..
                },
                _,
            ) => prismattyc_mux::compat::mismatch_message(*server_generation).0,
            (ServerState::Running, Some((sessions, spaces))) => {
                format!("pmux server · {}", counts_label(sessions, spaces))
            }
            _ => "pmux server".to_owned(),
        };
        rows.push(PaletteRow::status(tone, badge.into(), status));
        let (label, detail) = match self.mux_action() {
            Some(CardAction::Start) => (
                "Start the pmux server",
                "Start the server and restore saved sessions".to_owned(),
            ),
            Some(CardAction::Stop) => (
                "Stop the pmux server…",
                match self.stop_confirmation {
                    Some(StopConfirmation::Counting(_)) => "Counting running sessions…".into(),
                    Some(StopConfirmation::Ready(count)) => {
                        let sessions = if count == 1 { "session" } else { "sessions" };
                        format!("Enter or click again to save {count} {sessions} and stop · Esc cancels")
                    }
                    None => "Save every session, then stop the server".into(),
                },
            ),
            _ => return,
        };
        rows.push(PaletteRow::plain(label.into(), detail, "Enter".into()));
    }

    /// Show `live` counts beside the Running badge. Returns whether the
    /// Multiplexer page needs a repaint.
    fn on_mux(&self) -> bool {
        Section::ALL[self.section] == Section::Mux
    }

    fn update_live(&mut self, live: Option<(usize, usize)>) -> bool {
        let live = live.filter(|_| self.server == ServerState::Running);
        if self.live == live {
            return false;
        }
        self.live = live;
        Section::ALL[self.section] == Section::Mux
    }

    fn update_server(&mut self, server: &ServerState, busy: bool) -> bool {
        if self.server == *server && self.server_busy == busy {
            return false;
        }
        let before = usize::from(self.server_action().is_some());
        self.server = server.clone();
        self.server_busy = busy;
        let after = usize::from(self.server_action().is_some());
        self.stop_confirmation = None;
        if before != after {
            let mux = Section::ALL
                .iter()
                .position(|section| *section == Section::Mux)
                .unwrap();
            let remap = |row: usize| row.saturating_sub(before) + after;
            self.remembered[mux] = remap(self.remembered[mux]);
            if self.section == mux {
                if let Focus::Rows(row) = &mut self.focus {
                    *row = remap(*row);
                }
                self.scroll = 0;
            }
        }
        Section::ALL[self.section] == Section::Mux
    }

    fn activate_server(&mut self, action: CardAction) {
        match (action, &self.stop_confirmation) {
            (CardAction::Start, _) | (CardAction::Stop, Some(StopConfirmation::Ready(_))) => {
                self.stop_confirmation = None;
                self.server_request = Some(action);
            }
            (CardAction::Stop, None) => {
                let Some(socket) = self.server_socket.clone() else {
                    self.notice = "Could not find the pmux server socket".into();
                    return;
                };
                self.notice.clear();
                let (tx, rx) = mpsc::channel();
                let wake = self.wake.clone();
                self.stop_confirmation = Some(StopConfirmation::Counting(rx));
                std::thread::spawn(move || {
                    let count = crate::attach_log::live_snapshot_at(&socket)
                        .map(|snapshot| snapshot.sessions.len());
                    let _ = tx.send(count);
                    wake();
                });
            }
            _ => {}
        }
    }

    fn configured(&self, control: &Control) -> Option<toml::Value> {
        crate::config_document::value_at(&self.values, &control.paths[0]).cloned()
    }

    fn effective_display(
        &self,
        control: &Control,
        theme: &crate::theme::Theme,
        keymap: &crate::keybind::KeyMap,
        default_keymap: &crate::keybind::KeyMap,
    ) -> (String, [Option<[u8; 3]>; 2]) {
        let key = control.key();
        match &control.kind {
            Kind::Binding(action) => {
                if let Some(value) = self.configured(control) {
                    let empty = matches!(&value, toml::Value::Array(items) if items.is_empty());
                    if empty {
                        return ("disabled".into(), [None, None]);
                    }
                    let label = keymap.label(*action);
                    if !label.is_empty() {
                        return (label, [None, None]);
                    }
                    return (format_toml_value(&value), [None, None]);
                }
                let label = default_keymap.label(*action);
                if label.is_empty() {
                    ("unbound (default)".into(), [None, None])
                } else {
                    (format!("{label} (default)"), [None, None])
                }
            }
            Kind::Color => {
                if let Some(toml::Value::String(hex)) = self.configured(control) {
                    let swatch = parse_hex_rgb(&hex);
                    return (hex, [swatch, None]);
                }
                if let Some(rgb) = theme_color_for_key(theme, &key) {
                    return (format!("{} (default)", format_rgb(rgb)), [Some(rgb), None]);
                }
                ("default".into(), [None, None])
            }
            Kind::Pair => {
                let fg_cfg = crate::config_document::value_at(&self.values, &control.paths[0])
                    .and_then(toml::Value::as_str);
                let bg_cfg = control
                    .paths
                    .get(1)
                    .and_then(|path| crate::config_document::value_at(&self.values, path))
                    .and_then(toml::Value::as_str);
                if fg_cfg.is_some() || bg_cfg.is_some() {
                    let fg_text = fg_cfg.unwrap_or("default");
                    let bg_text = bg_cfg.unwrap_or("default");
                    return (
                        format!("{fg_text} / {bg_text}"),
                        [
                            fg_cfg.and_then(parse_hex_rgb),
                            bg_cfg.and_then(parse_hex_rgb),
                        ],
                    );
                }
                let (fg, bg) = if key.contains("cursor") {
                    (theme.cursor_fg, theme.cursor_bg)
                } else {
                    (theme.selection_fg, theme.selection_bg)
                };
                match (fg, bg) {
                    (Some(fg), Some(bg)) => (
                        format!("{} / {} (default)", format_rgb(fg), format_rgb(bg)),
                        [Some(fg), Some(bg)],
                    ),
                    _ => ("auto (default)".into(), [None, None]),
                }
            }
            Kind::Ansi => {
                if self.configured(control).is_some() {
                    ("16 custom colors".into(), [None, None])
                } else {
                    ("16 theme colors (default)".into(), [None, None])
                }
            }
            Kind::BorderColor => {
                if let Some(value) = self.configured(control) {
                    let text = format_toml_value(&value);
                    let rgb = crate::raster::parse_focus_border(&text)
                        .map(crate::raster::focus_border_rgb)
                        .or_else(|| parse_hex_rgb(&text));
                    return (text, [rgb, None]);
                }
                let idx = crate::raster::DEFAULT_FOCUS_BORDER_INDEX;
                let name = crate::raster::focus_border_name(idx);
                let rgb = crate::raster::focus_border_rgb(idx);
                (format!("{name} (default)"), [Some(rgb), None])
            }
            Kind::Font => {
                if let Some(value) = self.configured(control) {
                    return (format_toml_value(&value), [None, None]);
                }
                if !self.effective_font.is_empty() {
                    (format!("{} (default)", self.effective_font), [None, None])
                } else {
                    ("bundled JetBrains Mono NF (default)".into(), [None, None])
                }
            }
            Kind::Theme => {
                if let Some(value) = self.configured(control) {
                    return (format_toml_value(&value), [None, None]);
                }
                (
                    format!("{} (default)", crate::theme::shipped_default().id),
                    [None, None],
                )
            }
            Kind::ChipWidth => {
                if let Some(value) = self.configured(control) {
                    return (format_toml_value(&value), [None, None]);
                }
                ("auto (default)".into(), [None, None])
            }
            Kind::Strings => {
                if let Some(toml::Value::Array(items)) = self.configured(control) {
                    if items.is_empty() {
                        return ("none".into(), [None, None]);
                    }
                    if items.len() <= 2 {
                        let joined = items
                            .iter()
                            .map(format_toml_value)
                            .collect::<Vec<_>>()
                            .join(", ");
                        return (joined, [None, None]);
                    }
                    return (format!("{} entries", items.len()), [None, None]);
                }
                if key == "mux.resume_trusted" {
                    return ("editors & Git UIs (default)".into(), [None, None]);
                }
                if let Some(toml::Value::Array(items)) = &control.default {
                    if !items.is_empty() {
                        let joined = items
                            .iter()
                            .map(format_toml_value)
                            .collect::<Vec<_>>()
                            .join(", ");
                        return (format!("{joined} (default)"), [None, None]);
                    }
                }
                ("none (default)".into(), [None, None])
            }
            Kind::Remote => {
                let count = self.config.remote.as_ref().map_or(0, Vec::len);
                if count == 0 {
                    ("none (default)".into(), [None, None])
                } else if count == 1 {
                    ("1 destination".into(), [None, None])
                } else {
                    (format!("{count} destinations"), [None, None])
                }
            }
            _ => {
                if let Some(value) = self.configured(control) {
                    return (format_toml_value(&value), [None, None]);
                }
                if let Some(default) = &control.default {
                    return (
                        format!("{} (default)", format_toml_value(default)),
                        [None, None],
                    );
                }
                let fallback = match key.as_str() {
                    "chrome_style" => "graphite (default)",
                    "bar_color" => "theme (default)",
                    "layout" => "bars (default)",
                    "space_autosave" => "follows Spaces autosave (default)",
                    "background_image" => "none (default)",
                    "mux.socket" => "auto (default)",
                    "mux.shell" => "login shell (default)",
                    "mux.activity_webhook_url" | "mux.activity_webhook_secret_file" => {
                        "off (default)"
                    }
                    _ => "default",
                };
                (fallback.into(), [None, None])
            }
        }
    }

    fn control_detail(&self, control: &Control) -> PaletteDetail {
        let mut text = if control.help.is_empty() {
            control.label.clone()
        } else {
            control.help.clone()
        };
        if control.key() == "font" && !self.effective_font.is_empty() {
            text.push_str(&format!(" Active font: {}.", self.effective_font));
        }
        if control.key() == "font" && std::env::var_os("PRISMATTYC_HOST_FONT").is_some() {
            text.push_str(" Environment font takes precedence when loadable.");
        }
        if control.key() == "focus_border"
            && (std::env::var_os("PRISMATTYC_FOCUS_BORDER").is_some()
                || std::env::var_os("PRISMATTYC_FOCUS_COLOR").is_some())
        {
            text.push_str(" Environment/CLI override may take precedence.");
        }
        let interaction = if control.kind.cycles_on_enter() {
            "Enter cycles · Shift+Enter opens editor"
        } else if matches!(control.kind, Kind::Integer { .. } | Kind::Float { .. }) {
            "←/→ steps · Enter opens editor"
        } else {
            "Enter opens editor"
        };
        let key = control.key();
        let meta = if self.is_searching() {
            format!(
                "{} · {} · {} · key: {}",
                control.section.label(),
                control.timing,
                interaction,
                key
            )
        } else {
            format!("{} · {} · key: {}", control.timing, interaction, key)
        };
        let preview = self.control_preview(control);
        PaletteDetail {
            name: control.label.clone(),
            text,
            chords: String::new(),
            config_key: key,
            meta_line: Some(meta),
            preview,
        }
    }

    fn control_preview(&self, control: &Control) -> Option<PalettePreview> {
        match control.section {
            Section::Fonts => {
                let font_name = self
                    .config
                    .font
                    .as_deref()
                    .and_then(|path| path.file_name().or(Some(path.as_os_str())))
                    .map(|name| name.to_string_lossy().into_owned())
                    .filter(|name| !name.trim().is_empty())
                    .or_else(|| {
                        (!self.effective_font.is_empty()).then(|| self.effective_font.clone())
                    })
                    .unwrap_or_else(|| "JetBrains Mono NF".into());
                let px = self
                    .config
                    .font_px
                    .unwrap_or(crate::config_template::DEFAULT_FONT_PX);
                let ligatures = if self.config.font_ligatures.unwrap_or(false) {
                    "ligatures on"
                } else {
                    "ligatures off"
                };
                Some(PalettePreview::FontSpecimen {
                    label: format!("Live font preview · {font_name} · {px:.1}px · {ligatures}"),
                    specimen: "0O 1Il {} [] != -> === <= >=  The quick brown fox 0123456789".into(),
                })
            }
            Section::Colors => {
                let theme = self.config.loaded_theme();
                if matches!(control.kind, Kind::Ansi) {
                    let swatches = theme
                        .ansi
                        .iter()
                        .enumerate()
                        .map(|(i, rgb)| (*rgb, format!("{i}")))
                        .collect();
                    Some(PalettePreview::ColorSwatches {
                        label: format!("Live ANSI 16 preview · {}", theme.id),
                        swatches,
                    })
                } else {
                    let mut swatches = vec![
                        (theme.default_fg, "fg".into()),
                        (theme.default_bg, "bg".into()),
                        (theme.chrome_fg, "chrome".into()),
                        (theme.chrome_bg, "bar".into()),
                        (theme.tab_active_bg, "tab".into()),
                        (theme.overlay_bg, "overlay".into()),
                    ];
                    if let Some(rgb) = theme.cursor_bg.or(theme.cursor_fg) {
                        swatches.push((rgb, "cursor".into()));
                    }
                    if let Some(rgb) = theme.selection_bg {
                        swatches.push((rgb, "select".into()));
                    }
                    swatches.push((theme.active_badge, "active".into()));
                    swatches.push((theme.attention_badge, "alert".into()));
                    Some(PalettePreview::ColorSwatches {
                        label: format!("Live theme swatches · {}", theme.id),
                        swatches,
                    })
                }
            }
            _ => None,
        }
    }

    /// Detail card for the currently selected Full Settings row, shared with
    /// the Command Palette detail box painter.
    pub fn detail(&self) -> Option<PaletteDetail> {
        match &self.focus {
            Focus::Editing(editor) => Some(self.control_detail(&self.controls[editor.control])),
            Focus::Sections => {
                let section = Section::ALL[self.section];
                let text = if !self.notice.is_empty() {
                    self.notice.clone()
                } else {
                    "Use ←/→ to switch sections, ↓ to browse settings, or Esc to close.".into()
                };
                let count = self.row_count();
                let items = if count == 1 { "item" } else { "items" };
                Some(PaletteDetail {
                    name: section.label().into(),
                    text,
                    chords: String::new(),
                    config_key: String::new(),
                    meta_line: Some(format!(
                        "Section {} of {} · {count} {items}",
                        self.section + 1,
                        Section::ALL.len(),
                    )),
                    preview: None,
                })
            }
            Focus::Rows(row) => {
                if self.is_searching() {
                    return self
                        .control_at(*row)
                        .map(|index| self.control_detail(&self.controls[index]));
                }
                if Section::ALL[self.section] == Section::Plugins {
                    let rows = self.plugins.rows();
                    let selected = rows.get(*row)?;
                    return Some(PaletteDetail {
                        name: selected.name.clone(),
                        text: selected.describe.clone(),
                        chords: String::new(),
                        config_key: String::new(),
                        meta_line: Some(self.plugins.notice().into()),
                        preview: None,
                    });
                }
                if let Some(index) = self.control_at(*row) {
                    return Some(self.control_detail(&self.controls[index]));
                }
                if self.open_config_row() == Some(*row) {
                    return Some(PaletteDetail {
                        name: OPEN_CONFIG_LABEL.into(),
                        text: "Open config.toml in $VISUAL or $EDITOR for raw TOML edits.".into(),
                        chords: String::new(),
                        config_key: "open_config".into(),
                        meta_line: Some("Enter opens editor · Esc back · key: open_config".into()),
                        preview: None,
                    });
                }
                if *row == 0 {
                    if let Some(action) = self.mux_action() {
                        let (name, text) = match action {
                            CardAction::Start => (
                                "Start the pmux server",
                                "Start the local multiplexer server and restore saved sessions.",
                            ),
                            CardAction::Stop => (
                                "Stop the pmux server",
                                "Save every running session cleanly, then stop the local multiplexer server.",
                            ),
                            _ => return None,
                        };
                        return Some(PaletteDetail {
                            name: name.into(),
                            text: text.into(),
                            chords: String::new(),
                            config_key: String::new(),
                            meta_line: Some("Enter activates · Esc cancels".into()),
                            preview: None,
                        });
                    }
                }
                None
            }
        }
    }

    fn root_rows(&self) -> Vec<PaletteRow> {
        if self.is_searching() {
            let matches = self.search_indices();
            if matches.is_empty() {
                return vec![PaletteRow::status(
                    StatusTone::Notice,
                    "No matches".into(),
                    format!("No settings match \"{}\"", self.query.trim()),
                )];
            }
            return self.control_rows(matches).collect();
        }
        if Section::ALL[self.section] == Section::Plugins {
            let notice = self.plugins.notice();
            let detail = if notice.is_empty() {
                "←/→ sections · ↓ plug-ins · Escape close".into()
            } else {
                format!("←/→ sections · {notice}")
            };
            let mut rows = vec![PaletteRow::plain("Plug-ins".into(), detail, String::new())];
            rows.extend(self.plugins.rows());
            return rows;
        }
        let mut rows = vec![PaletteRow::plain(
            Section::ALL[self.section].label().into(),
            if self.notice.is_empty() {
                "←/→ sections · ↓ settings · Escape close".into()
            } else {
                self.notice.clone()
            },
            String::new(),
        )];
        if Section::ALL[self.section] == Section::Mux {
            self.server_rows(&mut rows);
        }
        rows.extend(self.control_rows(self.indices()));
        rows.push(PaletteRow::plain(
            OPEN_CONFIG_LABEL.into(),
            "Edit config.toml directly in your editor".into(),
            "Open".into(),
        ));
        rows
    }

    fn control_rows(&self, indices: Vec<usize>) -> impl Iterator<Item = PaletteRow> + '_ {
        let theme = self.config.loaded_theme();
        let default_keymap = crate::keybind::KeyMap::default();
        let keymap = crate::keybind::KeyMap::from_config(self.config.keys.as_ref())
            .unwrap_or_else(|_| default_keymap.clone());
        indices.into_iter().map(move |index| {
            let control = &self.controls[index];
            let (value, swatches) =
                self.effective_display(control, &theme, &keymap, &default_keymap);
            let (chord_label, affordance) = self.row_control(control);
            PaletteRow::plain(control.label.clone(), value, chord_label)
                .with_swatches(swatches)
                .with_control(affordance)
        })
    }

    fn row_control(&self, control: &Control) -> (String, Option<RowControl>) {
        match &control.kind {
            Kind::Bool => {
                let on = self
                    .configured(control)
                    .as_ref()
                    .or(control.default.as_ref())
                    .and_then(toml::Value::as_bool)
                    .unwrap_or(false);
                (
                    if on { "ON" } else { "OFF" }.into(),
                    Some(RowControl::Toggle { on }),
                )
            }
            Kind::Choice(choices) => {
                let active_str = if control.key() == "space_rail" {
                    Some(self.config.space_rail().as_str().to_owned())
                } else if let Some(val) =
                    self.configured(control).or_else(|| control.default.clone())
                {
                    val.as_str().map(str::to_owned)
                } else {
                    match control.key().as_str() {
                        "chrome_style" => Some("graphite".into()),
                        "layout" => Some("bars".into()),
                        _ => None,
                    }
                };
                let active = active_str
                    .as_deref()
                    .and_then(|value| choices.iter().position(|choice| choice == value));
                let chord = choices.join(" | ");
                (
                    chord,
                    Some(RowControl::Segmented {
                        options: choices.clone(),
                        active,
                    }),
                )
            }
            Kind::Integer { .. } | Kind::Float { .. } => {
                let value = self
                    .configured(control)
                    .or_else(|| control.default.clone())
                    .map(|v| format_toml_value(&v))
                    .unwrap_or_else(|| "0".into());
                let chord = format!("− {value} +");
                (chord, Some(RowControl::Stepper { value }))
            }
            Kind::ChipWidth => {
                let value = self
                    .configured(control)
                    .map(|v| format_toml_value(&v))
                    .unwrap_or_else(|| "auto".into());
                let chord = format!("− {value} +");
                (chord, Some(RowControl::Stepper { value }))
            }
            _ => (
                if control.kind.cycles_on_enter() {
                    "Cycle".into()
                } else {
                    "Enter".into()
                },
                None,
            ),
        }
    }

    pub fn rows(&self) -> (String, Vec<PaletteRow>) {
        if let Focus::Editing(editor) = &self.focus {
            let rows = self.editor_rows(editor).into_iter().enumerate().map(|(index,row)| {
                let active = matches!(&editor.cursor,EditorFocus::Text{row,..}|EditorFocus::Capture{row,..} if *row==index);
                let (label, detail) = match &editor.cursor {
                    EditorFocus::Text{row:active_row,text,caret,..} if *active_row==index => {
                        let mut text:Vec<_>=text.chars().collect(); text.insert((*caret).min(text.len()), '│');
                        (format!("{}: {}",row_label(&row.command,&row.label),text.into_iter().collect::<String>()), row.detail)
                    }
                    // The label column is narrow; the instruction and any
                    // refusal go in the wider detail column.
                    EditorFocus::Capture{row:active_row,refused} if *active_row==index=>(
                        format!("{}: press a chord", row_label(&row.command,&row.label)),
                        match refused {
                            Some(reason)=>format!("{reason}. Esc cancels."),
                            None=>CAPTURE_HINT.into(),
                        },
                    ),
                    _=>(row.label,row.detail),
                };
                PaletteRow::plain(label,detail,if active {"Editing"}else{"Enter"}.into())
            }).collect();
            let header = if self.notice.is_empty() {
                self.controls[editor.control].label.clone()
            } else {
                format!("{} — {}", self.controls[editor.control].label, self.notice)
            };
            (header, rows)
        } else if self.is_searching() {
            let matches = self.search_indices().len();
            let noun = if matches == 1 { "match" } else { "matches" };
            (
                format!(
                    "SETTINGS SEARCH — {matches} {noun} across {} sections",
                    Section::ALL.len()
                ),
                self.root_rows(),
            )
        } else {
            (
                format!(
                    "SETTINGS — {} ({} / {})",
                    Section::ALL[self.section].label(),
                    self.section + 1,
                    Section::ALL.len()
                ),
                self.root_rows(),
            )
        }
    }

    /// Context-aware footer hint for the active settings view and input mode.
    #[must_use]
    pub fn footer(&self) -> &'static str {
        if self.is_searching() && !matches!(self.focus, Focus::Editing(_)) {
            return "Type to filter · ↑/↓ rows · ←/→ value · Enter edit/cycle · Esc clear search";
        }
        match &self.focus {
            Focus::Sections => "Type to search · ←/→ sections · ↓/Enter settings · Escape close",
            Focus::Rows(_) if Section::ALL[self.section] == Section::Plugins => {
                "↑/↓ rows · Enter select · Escape back"
            }
            Focus::Rows(row) => match self.control_at(*row) {
                Some(index)
                    if matches!(
                        self.controls[index].kind,
                        Kind::Bool
                            | Kind::Integer { .. }
                            | Kind::Float { .. }
                            | Kind::ChipWidth
                            | Kind::Choice(_)
                            | Kind::BorderColor
                    ) =>
                {
                    "↑/↓ rows · ←/→ value · Enter edit/cycle · Escape back"
                }
                Some(_) => "↑/↓ rows · Enter edit · Escape back",
                None => "↑/↓ rows · Enter select · Escape back",
            },
            Focus::Editing(editor) => match &editor.cursor {
                EditorFocus::Row(_) => "↑/↓ rows · ←/→ value · Enter select · Escape back",
                EditorFocus::Text { .. } => "Type value · ←/→ caret · Enter apply · Escape cancel",
                EditorFocus::Capture { .. } => "Press a key chord · Escape cancel",
            },
        }
    }

    pub fn selected(&self) -> usize {
        match &self.focus {
            Focus::Sections => 0,
            Focus::Rows(row) if self.is_searching() => *row,
            Focus::Rows(row) => row + 1,
            Focus::Editing(editor) => match &editor.cursor {
                EditorFocus::Row(row)
                | EditorFocus::Text { row, .. }
                | EditorFocus::Capture { row, .. } => *row,
            },
        }
    }

    /// Mouse selection uses the exact same row addresses as keyboard input.
    pub fn select(&mut self, index: usize) {
        if index != self.selected() {
            self.stop_confirmation = None;
        }
        let editor_len = if let Focus::Editing(editor) = &self.focus {
            self.editor_rows(editor).len()
        } else {
            0
        };
        let searching = self.is_searching();
        match &mut self.focus {
            Focus::Editing(editor) => {
                editor.cursor = EditorFocus::Row(index.min(editor_len.saturating_sub(1)))
            }
            _ if searching => {
                let count = self.row_count();
                if count > 0 {
                    let clamped = index.min(count.saturating_sub(1));
                    self.search_row = clamped;
                    self.focus = Focus::Rows(clamped);
                }
            }
            _ => {
                let row = (index.saturating_sub(1)).min(self.row_count().saturating_sub(1));
                self.focus = if index == 0 {
                    Focus::Sections
                } else {
                    self.remembered[self.section] = row;
                    Focus::Rows(row)
                };
            }
        }
    }

    pub fn scroll_rows(&mut self, rows: i32) {
        if matches!(
            self.focus,
            Focus::Editing(Editor {
                cursor: EditorFocus::Text { .. } | EditorFocus::Capture { .. },
                ..
            })
        ) {
            return;
        }
        let len = self
            .rows()
            .1
            .iter()
            .filter(|row| row.kind.focusable())
            .count();
        let selected = self
            .selected()
            .saturating_add_signed(rows as isize)
            .min(len.saturating_sub(1));
        self.select(selected);
    }

    pub fn hover(&mut self, index: usize) {
        if matches!(
            self.focus,
            Focus::Editing(Editor {
                cursor: EditorFocus::Text { .. } | EditorFocus::Capture { .. },
                ..
            })
        ) {
            return;
        }
        self.select(index);
    }

    pub fn activate(&mut self, index: usize) {
        let focus = std::mem::replace(&mut self.focus, Focus::Sections);
        self.focus = match focus {
            Focus::Editing(mut editor) => {
                if let EditorFocus::Text { row, text, .. } = &editor.cursor {
                    let row = *row;
                    let text = text.clone();
                    let cancel = self.editor_rows(&editor).get(index).is_some_and(|row| {
                        matches!(row.command, Command::Cancel | Command::Reload)
                    });
                    if !cancel {
                        if let Err(error) = self.set_editor_text(&mut editor, row, &text) {
                            self.notice = error;
                            self.focus = Focus::Editing(editor);
                            return;
                        }
                    }
                }
                Focus::Editing(editor)
            }
            other => other,
        };
        self.select(index);
        let _ = self.key_resolved(
            &Key::Dead(None),
            ModifiersState::empty(),
            false,
            (Some("activate"), None),
        );
    }

    /// Handle a key under the default keymap (tests).
    #[cfg(test)]
    pub fn input_key(&mut self, key: &Key, mods: ModifiersState, repeat: bool) -> InputResult {
        let actions = default_actions(key, mods, repeat);
        self.input_key_resolved(key, mods, repeat, actions)
    }

    /// Return true only when the modal closes. Every event is otherwise
    /// consumed. `actions` are the settings and text-field contexts'
    /// actions for the key.
    pub fn input_key_resolved(
        &mut self,
        key: &Key,
        mods: ModifiersState,
        repeat: bool,
        actions: (Option<&str>, Option<&str>),
    ) -> InputResult {
        let text_focus = matches!(
            self.focus,
            Focus::Editing(Editor {
                cursor: EditorFocus::Text { .. },
                ..
            })
        );
        if text_focus && actions.1 == Some("paste") {
            InputResult::Paste
        } else if self.key_resolved(key, mods, repeat, actions) {
            if std::mem::take(&mut self.open_config_requested) {
                InputResult::OpenConfig
            } else {
                InputResult::Close
            }
        } else {
            InputResult::Consumed
        }
    }

    /// Handle a key under the default keymap (tests).
    #[cfg(test)]
    pub fn key(&mut self, key: &Key, mods: ModifiersState, repeat: bool) -> bool {
        let actions = default_actions(key, mods, repeat);
        self.key_resolved(key, mods, repeat, actions)
    }

    /// Handle a key. `action` is the settings context's action for it and
    /// `text` the text-field context's; held Enter and Escape resolve to
    /// neither. Key capture reads the raw key.
    pub fn key_resolved(
        &mut self,
        key: &Key,
        mods: ModifiersState,
        repeat: bool,
        (action, text): (Option<&str>, Option<&str>),
    ) -> bool {
        let focus = std::mem::replace(&mut self.focus, Focus::Sections);
        if !matches!(focus, Focus::Editing(_)) {
            if action == Some("cancel") && !self.query.is_empty() {
                self.query.clear();
                self.scroll = 0;
                self.search_row = 0;
                self.focus = Focus::Sections;
                return false;
            }
            if text == Some("delete_back") && !self.query.is_empty() {
                self.query.pop();
                self.scroll = 0;
                self.search_row = 0;
                self.focus = if self.is_searching() {
                    Focus::Rows(0)
                } else {
                    Focus::Sections
                };
                return false;
            }
            if action.is_none() && !mods.control_key() && !mods.super_key() && !mods.alt_key() {
                let typed: Option<String> = match key {
                    Key::Character(value) => {
                        let filtered: String =
                            value.chars().filter(|ch| !ch.is_control()).collect();
                        (!filtered.is_empty()).then_some(filtered)
                    }
                    Key::Named(NamedKey::Space) => Some(" ".into()),
                    _ => None,
                };
                if let Some(typed) = typed {
                    if self.query.len() + typed.len() <= 256 {
                        self.query.push_str(&typed);
                    }
                    self.scroll = 0;
                    self.search_row = 0;
                    self.focus = if self.is_searching() {
                        Focus::Rows(0)
                    } else {
                        Focus::Sections
                    };
                    return false;
                }
            }
            if self.is_searching() {
                let row = match focus {
                    Focus::Rows(row) => row,
                    _ => 0,
                };
                let row_count = self.row_count();
                let clamped = row.min(row_count.saturating_sub(1));
                self.search_row = clamped;
                self.focus = Focus::Rows(clamped);
                match action {
                    Some("cancel") => {
                        self.query.clear();
                        self.scroll = 0;
                        self.search_row = 0;
                        self.focus = Focus::Sections;
                    }
                    Some("up") => {
                        let next = clamped.saturating_sub(1);
                        self.search_row = next;
                        self.focus = Focus::Rows(next);
                    }
                    Some("down") => {
                        let next = (clamped + 1).min(row_count.saturating_sub(1));
                        self.search_row = next;
                        self.focus = Focus::Rows(next);
                    }
                    Some(step @ ("left" | "right")) if self.pending.is_none() => {
                        if let Some(index) = self.control_at(clamped) {
                            self.step(index, step == "right");
                        }
                    }
                    Some(how @ ("activate" | "edit")) if self.pending.is_none() => {
                        if let Some(index) = self.control_at(clamped) {
                            if how == "edit" || !self.controls[index].kind.cycles_on_enter() {
                                self.edit(index);
                            } else {
                                self.cycle(index);
                            }
                        }
                    }
                    _ => {}
                }
                return false;
            }
        }
        match focus {
            Focus::Sections => match action {
                Some("cancel") => return true,
                Some("left") => {
                    self.section = (self.section + Section::ALL.len() - 1) % Section::ALL.len();
                    self.scroll = 0;
                }
                Some("right") => {
                    self.section = (self.section + 1) % Section::ALL.len();
                    self.scroll = 0;
                }
                Some("down" | "activate" | "edit") => {
                    self.focus = Focus::Rows(
                        self.remembered[self.section].min(self.row_count().saturating_sub(1)),
                    )
                }
                _ => {}
            },
            Focus::Rows(mut row) if Section::ALL[self.section] == Section::Plugins => {
                row = row.min(self.row_count().saturating_sub(1));
                self.focus = Focus::Rows(row);
                match action {
                    Some("cancel") => self.focus = Focus::Sections,
                    Some("up") => {
                        self.focus = if row == 0 {
                            Focus::Sections
                        } else {
                            Focus::Rows(row - 1)
                        }
                    }
                    Some("down") => {
                        self.focus = Focus::Rows((row + 1).min(self.row_count().saturating_sub(1)))
                    }
                    Some("activate" | "edit") if self.plugins.activate(row) => {
                        self.focus = Focus::Rows(0);
                        self.scroll = 0;
                    }
                    _ => {}
                }
                if let Focus::Rows(row) = self.focus {
                    self.remembered[self.section] = row;
                }
            }
            Focus::Rows(mut row) => {
                let row_count = self.row_count();
                row = row.min(row_count.saturating_sub(1));
                self.focus = Focus::Rows(row);
                match action {
                    Some("cancel") if self.stop_confirmation.take().is_some() => {}
                    Some("cancel") => self.focus = Focus::Sections,
                    Some("up") => {
                        self.focus = if row == 0 {
                            Focus::Sections
                        } else {
                            Focus::Rows(row - 1)
                        }
                    }
                    Some("down") => {
                        self.focus = Focus::Rows((row + 1).min(row_count.saturating_sub(1)))
                    }
                    Some(step @ ("left" | "right")) if self.pending.is_none() => {
                        if let Some(index) = self.control_at(row) {
                            self.step(index, step == "right");
                        }
                    }
                    Some(how @ ("activate" | "edit")) if self.pending.is_none() => {
                        if self.open_config_row() == Some(row) {
                            self.open_config_requested = true;
                            return true;
                        } else if let Some(action) = self.mux_action().filter(|_| row == 0) {
                            self.activate_server(action);
                        } else if let Some(index) = self.control_at(row) {
                            if how == "edit" || !self.controls[index].kind.cycles_on_enter() {
                                self.edit(index)
                            } else {
                                self.cycle(index);
                            }
                        }
                    }
                    _ => {}
                }
                if let Focus::Rows(row) = self.focus {
                    self.remembered[self.section] = row;
                }
                if !matches!(self.focus, Focus::Rows(0)) {
                    self.stop_confirmation = None;
                }
            }
            Focus::Editing(mut editor) => {
                self.editor_key(&mut editor, key, mods, repeat, (action, text));
                if !matches!(self.focus, Focus::Rows(_)) {
                    self.focus = Focus::Editing(editor);
                }
            }
        }
        if Section::ALL[self.section] == Section::Plugins {
            self.plugins.enter();
        }
        false
    }

    /// Enter on a discrete row: a boolean flips; other kinds step forward.
    fn cycle(&mut self, index: usize) {
        let control = &self.controls[index];
        let forward = match &control.kind {
            Kind::Bool => !self
                .configured(control)
                .as_ref()
                .or(control.default.as_ref())
                .and_then(toml::Value::as_bool)
                .unwrap_or(false),
            _ => true,
        };
        self.step(index, forward);
    }

    fn step(&mut self, index: usize, right: bool) {
        let control = &self.controls[index];
        let before = self.configured(control);
        let current = before.as_ref().or(control.default.as_ref());
        let next = match &control.kind {
            Kind::Bool => Some(toml::Value::Boolean(right)),
            Kind::Integer { min, max, step } => Some(toml::Value::Integer(
                current
                    .and_then(toml::Value::as_integer)
                    .unwrap_or(*min)
                    .saturating_add(if right { *step } else { -*step })
                    .clamp(*min, *max),
            )),
            Kind::Float { min, max, step } => {
                let value = current
                    .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)))
                    .unwrap_or(*min);
                Some(toml::Value::Float(
                    ((value + if right { *step } else { -*step }).clamp(*min, *max) * 10000.0)
                        .round()
                        / 10000.0,
                ))
            }
            Kind::ChipWidth => {
                let old = current.and_then(toml::Value::as_integer).unwrap_or(0);
                let value = if right {
                    if old == 0 {
                        6
                    } else {
                        old.saturating_add(1).min(40)
                    }
                } else if old <= 6 {
                    0
                } else {
                    old.saturating_sub(1)
                };
                Some(value.into())
            }
            Kind::Choice(choices) => {
                let normalized = if control.key() == "space_rail" {
                    Some(self.config.space_rail().as_str().into())
                } else {
                    None
                };
                Some(cycle_choice(
                    choices,
                    normalized.as_ref().or(current),
                    right,
                ))
            }
            Kind::BorderColor => {
                let index = current
                    .and_then(|value| {
                        value
                            .as_str()
                            .map(str::to_owned)
                            .or_else(|| value.as_integer().map(|index| index.to_string()))
                    })
                    .and_then(|value| crate::raster::parse_focus_border(&value))
                    .unwrap_or(0);
                let index = if right {
                    crate::raster::cycle_focus_border(index)
                } else {
                    crate::raster::cycle_focus_border_back(index)
                };
                Some(crate::raster::FOCUS_BORDER_PALETTE[index].0.into())
            }
            _ => {
                self.notice = "Enter opens this editor and its reset controls".into();
                None
            }
        };
        if let Some(value) = next {
            self.submit(Edit {
                changes: vec![Change {
                    path: control.paths[0].clone(),
                    expected: before,
                    value: Some(value),
                }],
                remote: None,
            });
        }
    }

    fn edit(&mut self, index: usize) {
        let control = &self.controls[index];
        let value = self.configured(control);
        let draft = match &control.kind {
            Kind::Strings => Draft::Strings(strings(value.as_ref())),
            Kind::Binding(action) => {
                let values = match value {
                    Some(toml::Value::String(value)) => vec![value],
                    Some(toml::Value::Array(values)) => values
                        .into_iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect(),
                    _ => self.config.loaded_keymap().spellings(*action),
                };
                Draft::Binding(values)
            }
            Kind::Ansi => Draft::Ansi(
                value
                    .as_ref()
                    .map(|v| strings(Some(v)))
                    .unwrap_or_else(|| self.config.loaded_theme().ansi.iter().map(rgb).collect()),
            ),
            Kind::Remote => Draft::Remote(crate::config_document::destinations(&self.config)),
            Kind::Font => {
                if !self.fonts_loaded && self.font_scan.is_none() {
                    let (tx, rx) = mpsc::channel();
                    let wake = self.wake.clone();
                    std::thread::spawn(move || {
                        let _ = tx.send(fonts::installed());
                        wake();
                    });
                    self.font_scan = Some(rx);
                }
                Draft::Font(value.and_then(|v| v.as_str().map(str::to_owned)))
            }
            Kind::Theme => Draft::Theme(
                value
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default(),
            ),
            Kind::Pair => {
                let theme = self.config.loaded_theme();
                let cursor = control.key().contains("cursor");
                let defaults = if cursor {
                    [
                        theme.cursor_fg.unwrap_or(theme.default_bg),
                        theme.cursor_bg.unwrap_or(theme.default_fg),
                    ]
                } else {
                    [
                        theme.selection_fg.unwrap_or(theme.default_fg),
                        theme.selection_bg.unwrap_or(theme.default_bg),
                    ]
                };
                Draft::Fields(
                    control
                        .paths
                        .iter()
                        .zip(defaults)
                        .map(|(path, default)| {
                            crate::config_document::value_at(&self.values, path)
                                .cloned()
                                .unwrap_or_else(|| rgb(&default).into())
                        })
                        .collect(),
                )
            }
            _ => Draft::Fields(vec![value
                .or_else(|| control.default.clone())
                .unwrap_or_else(|| {
                    if matches!(control.kind, Kind::Color) {
                        "#808080".into()
                    } else {
                        "".into()
                    }
                })]),
        };
        self.notice.clear();
        self.scroll = 0;
        self.focus = Focus::Editing(Editor {
            control: index,
            base: self.values.clone(),
            remote_before: crate::config_document::destinations(&self.config),
            draft,
            cursor: EditorFocus::Row(0),
        });
    }

    fn submit(&mut self, edit: Edit) {
        if self.pending.is_some() {
            return;
        }
        let path = self.path.clone();
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        self.notice = "Saving…".into();
        let wake = self.wake.clone();
        std::thread::spawn(move || {
            let _ = tx.send(
                crate::config_document::commit(&path, edit).map_err(|error| format!("{error:#}")),
            );
            wake();
        });
    }

    /// Receipts settle on completion; no exact watcher-revision equality wait.
    /// The watcher may legitimately coalesce several saves into a later snapshot.
    pub fn poll(&mut self) -> (bool, bool) {
        let mut changed = self.plugins.poll();
        if let Some(StopConfirmation::Counting(receiver)) = &self.stop_confirmation {
            match receiver.try_recv() {
                Ok(Some(count)) => {
                    self.stop_confirmation = Some(StopConfirmation::Ready(count));
                    changed = true;
                }
                Ok(None) | Err(mpsc::TryRecvError::Disconnected) => {
                    self.stop_confirmation = None;
                    self.notice = "Could not count running sessions. Try again.".into();
                    changed = true;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let editing_text = matches!(
            self.focus,
            Focus::Editing(Editor {
                cursor: EditorFocus::Text { .. } | EditorFocus::Capture { .. },
                ..
            })
        );
        if !editing_text {
            if let Some(choices) = self.font_scan.as_ref().and_then(|rx| rx.try_recv().ok()) {
                let selected = if let Focus::Editing(editor) = &self.focus {
                    self.editor_rows(editor)
                        .get(self.selected())
                        .map(|row| row.command.clone())
                } else {
                    None
                };
                self.font_choices.extend(choices);
                self.font_scan = None;
                self.fonts_loaded = true;
                changed = true;
                if let Some(command) = selected {
                    let position = if let Focus::Editing(editor) = &self.focus {
                        self.editor_rows(editor)
                            .iter()
                            .position(|row| row.command == command)
                    } else {
                        None
                    };
                    if let (Some(position), Focus::Editing(editor)) = (position, &mut self.focus) {
                        editor.cursor = EditorFocus::Row(position);
                    }
                }
            }
        }
        let result = self.pending.as_ref().and_then(|rx| match rx.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Disconnected) => Some(Err("settings writer stopped".into())),
            Err(mpsc::TryRecvError::Empty) => None,
        });
        if let Some(result) = result {
            changed = true;
            self.pending = None;
            match result {
                Ok(receipt) => {
                    self.values = receipt
                        .document
                        .to_string()
                        .parse()
                        .expect("validated receipt document");
                    self.document = receipt.document;
                    self.config = receipt.config;
                    self.notice = receipt
                        .durability_warning
                        .map(|warning| format!("Saved; durability warning: {warning}"))
                        .unwrap_or_else(|| "Saved. Live options reload automatically.".into());
                    self.focus = self.restore_row_focus();
                    if self.refresh_pending {
                        self.refresh_pending = false;
                        self.refresh();
                        self.notice
                            .push_str(" Current file refreshed after a newer reload.");
                    }
                    return (true, !self.config.settings_panel.unwrap_or(true));
                }
                Err(error) => {
                    self.notice = format!("Could not save: {error}");
                    if self.refresh_pending {
                        self.refresh_pending = false;
                        self.refresh();
                    }
                }
            }
        }
        (changed, false)
    }

    pub fn refresh(&mut self) {
        if self.pending.is_some() {
            self.refresh_pending = true;
            return;
        }
        if let Ok(raw) = std::fs::read_to_string(&self.path) {
            if let (Ok(document), Ok(values), Ok(config)) =
                (raw.parse(), raw.parse(), config::parse(&raw, &self.path))
            {
                self.document = document;
                self.values = values;
                self.config = config;
            }
        }
    }
}

fn strings(value: Option<&toml::Value>) -> Vec<String> {
    value
        .and_then(toml::Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(toml::Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}
fn rgb(value: &[u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", value[0], value[1], value[2])
}
fn cycle_choice(choices: &[String], current: Option<&toml::Value>, right: bool) -> toml::Value {
    let selected = current
        .and_then(toml::Value::as_str)
        .and_then(|value| choices.iter().position(|choice| choice == value))
        .unwrap_or(0);
    let next = if right {
        (selected + 1) % choices.len()
    } else {
        (selected + choices.len() - 1) % choices.len()
    };
    choices[next].clone().into()
}
/// The detail shown while a binding waits for a chord.
const CAPTURE_HINT: &str = "Esc cancels. Enter and Escape bind with Ctrl, Alt or Super.";

fn row_label<'a>(_command: &Command, label: &'a str) -> &'a str {
    label.split(':').next().unwrap_or(label)
}

impl Panel {
    fn editor_rows(&self, editor: &Editor) -> Vec<EditorRow> {
        let mut rows = Vec::new();
        let mut add = |label: String, detail: &str, command: Command| {
            rows.push(EditorRow {
                label,
                detail: detail.into(),
                command,
            })
        };
        match &editor.draft {
            Draft::Fields(values) => {
                for (index, value) in values.iter().enumerate() {
                    let label = if values.len() == 2 {
                        if index == 0 {
                            "Foreground"
                        } else {
                            "Background"
                        }
                    } else {
                        "Value"
                    };
                    add(
                        format!("{label}: {}", display_value(value)),
                        "←/→ adjusts choices; Enter enters an exact value",
                        Command::Field(index),
                    );
                }
            }
            Draft::Strings(values) | Draft::Binding(values) => {
                for (index, value) in values.iter().enumerate() {
                    add(
                        format!("{}: {value}", index + 1),
                        if matches!(editor.draft, Draft::Binding(_)) {
                            "Enter captures a chord"
                        } else {
                            "Enter edits this entry"
                        },
                        Command::Field(index),
                    );
                    add(
                        format!("Move entry {} earlier", index + 1),
                        "Preserve the entry and its position-dependent priority",
                        Command::Earlier(index),
                    );
                    add(
                        format!("Move entry {} later", index + 1),
                        "",
                        Command::Later(index),
                    );
                    add(
                        format!("Remove entry {}", index + 1),
                        "Removes this entry only",
                        Command::Remove(index),
                    );
                }
                add("Add entry".into(), "", Command::Add);
            }
            Draft::Ansi(values) => {
                for (index, value) in values.iter().enumerate() {
                    add(
                        format!("ANSI {index}: {value}"),
                        "Hex RGB; all 16 colors save together",
                        Command::Field(index),
                    );
                }
            }
            Draft::Remote(records) => {
                for (index, record) in records.iter().enumerate() {
                    for (field, (label, value)) in [
                        ("ID", record.id.as_str()),
                        ("SSH alias", record.ssh.as_str()),
                        ("Label", record.label.as_deref().unwrap_or("")),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        add(
                            format!("Destination {} {label}: {value}", index + 1),
                            "All destination changes save together",
                            Command::RemoteField(index, field),
                        );
                    }
                    add(
                        format!("Move destination {} earlier", index + 1),
                        "",
                        Command::Earlier(index),
                    );
                    add(
                        format!("Move destination {} later", index + 1),
                        "",
                        Command::Later(index),
                    );
                    add(
                        format!("Delete destination {}", index + 1),
                        "Removes this whole record, including its extensions",
                        Command::Remove(index),
                    );
                }
                add(
                    "Add destination".into(),
                    "Enter an ID and SSH Host alias before saving",
                    Command::Add,
                );
            }
            Draft::Font(selected) => {
                for choice in &self.font_choices {
                    add(
                        format!(
                            "{}{}",
                            if *selected == choice.identity {
                                "✓ "
                            } else {
                                ""
                            },
                            choice.label
                        ),
                        "Keeps the normal glyph fallback chain",
                        Command::Font(choice.identity.clone()),
                    );
                }
                add(
                    format!("Custom font path: {}", selected.as_deref().unwrap_or("")),
                    "Enter a font file path",
                    Command::Custom,
                );
            }
            Draft::Theme(selected) => {
                add(
                    format!(
                        "{}Default theme",
                        if selected.is_empty() { "✓ " } else { "" }
                    ),
                    "Follow the application default",
                    Command::Theme(String::new()),
                );
                for theme in crate::theme::builtins() {
                    add(
                        format!(
                            "{}{}",
                            if selected == &theme.id { "✓ " } else { "" },
                            theme.name
                        ),
                        "Independent color overrides are retained",
                        Command::Theme(theme.id.clone()),
                    );
                }
                if let Some(parent) = self.path.parent() {
                    if let Ok(entries) = std::fs::read_dir(parent.join("themes")) {
                        let mut names: Vec<_> = entries
                            .flatten()
                            .filter_map(|entry| {
                                entry
                                    .path()
                                    .file_stem()
                                    .and_then(|name| name.to_str())
                                    .map(str::to_owned)
                            })
                            .collect();
                        names.sort();
                        for name in names {
                            add(
                                format!("Local theme: {name}"),
                                "Config-local themes directory",
                                Command::Theme(name),
                            );
                        }
                    }
                }
                add(
                    format!("Custom theme name/path: {selected}"),
                    "Built-in/local name or absolute TOML theme path",
                    Command::Custom,
                );
            }
        }
        add(
            "Save".into(),
            "Validate and save the complete edit",
            Command::Save,
        );
        add(
            "Reset / inherit".into(),
            "Remove this override; retain unrelated values",
            Command::Reset,
        );
        if self.controls[editor.control].key() == "spaces.autosave"
            || self.controls[editor.control].key() == "space_autosave"
        {
            add(
                "Reset both autosave layers".into(),
                "Remove canonical and legacy overrides",
                Command::ResetAll,
            );
        }
        add(
            "Reload from disk".into(),
            "Discard this draft and read current values",
            Command::Reload,
        );
        add("Cancel".into(), "Discard the draft", Command::Cancel);
        rows
    }

    fn editor_key(
        &mut self,
        editor: &mut Editor,
        key: &Key,
        mods: ModifiersState,
        repeat: bool,
        (action, text_action): (Option<&str>, Option<&str>),
    ) {
        let cursor = std::mem::replace(&mut editor.cursor, EditorFocus::Row(0));
        match cursor {
            EditorFocus::Capture { row, refused } => {
                // Capture records the raw key. A held Enter or Escape is
                // not a new press.
                if repeat && matches!(key, Key::Named(NamedKey::Enter | NamedKey::Escape)) {
                    editor.cursor = EditorFocus::Capture { row, refused };
                    return;
                }
                // Escape on its own cancels and leaves the binding as it was.
                // With Ctrl, Alt or Super it is a chord like any other.
                if matches!(key, Key::Named(NamedKey::Escape))
                    && !(mods.control_key() || mods.alt_key() || mods.super_key())
                {
                    editor.cursor = EditorFocus::Row(row);
                    return;
                }
                editor.cursor = EditorFocus::Capture { row, refused };
                let spec = match key {
                    Key::Character(text) if text.chars().count() == 1 => {
                        Some(crate::keybind::KeySpec::Char(text.chars().next().unwrap()))
                    }
                    Key::Named(named) => match crate::keybind::key_name(*named) {
                        Some(name) => Some(crate::keybind::KeySpec::Named(name)),
                        None if !crate::keys::is_modifier_only(*named) => {
                            // A key with no chord name is refused rather than
                            // bound as some other key.
                            editor.cursor = EditorFocus::Capture {
                                row,
                                refused: Some(crate::keybind::UNNAMED_KEY.to_string()),
                            };
                            return;
                        }
                        None => None,
                    },
                    _ => None,
                };
                if let Some(spec) = spec {
                    let parsed = crate::keybind::capture_chord(
                        spec,
                        mods.control_key(),
                        mods.shift_key(),
                        mods.alt_key(),
                        mods.super_key(),
                    );
                    if let Err(reason) = &parsed {
                        editor.cursor = EditorFocus::Capture {
                            row,
                            refused: Some(reason.clone()),
                        };
                    }
                    if let Ok(chord) = parsed {
                        if let Some(Command::Field(index)) = self
                            .editor_rows(editor)
                            .get(row)
                            .map(|row| row.command.clone())
                        {
                            if let Draft::Binding(values) = &mut editor.draft {
                                values[index] = chord.to_string();
                            }
                        }
                        editor.cursor = EditorFocus::Row(row);
                    }
                }
            }
            EditorFocus::Text {
                row,
                mut text,
                mut caret,
                mut select_all,
            } => {
                let mut chars: Vec<char> = text.chars().collect();
                let mut finish = false;
                let mut cancel = false;
                match (text_action, action) {
                    (Some("caret_left"), _) => {
                        caret = caret.saturating_sub(1);
                        select_all = false;
                    }
                    (Some("caret_right"), _) => {
                        caret = (caret + 1).min(chars.len());
                        select_all = false;
                    }
                    (Some("line_start"), _) => {
                        caret = 0;
                        select_all = false;
                    }
                    (Some("line_end"), _) => {
                        caret = chars.len();
                        select_all = false;
                    }
                    (Some("delete_back"), _) => {
                        if select_all {
                            chars.clear();
                            caret = 0;
                            select_all = false;
                        } else if caret > 0 {
                            caret -= 1;
                            chars.remove(caret);
                        }
                    }
                    (Some("delete_forward"), _) => {
                        if select_all {
                            chars.clear();
                            caret = 0;
                            select_all = false;
                        } else if caret < chars.len() {
                            chars.remove(caret);
                        }
                    }
                    (Some("select_all"), _) => select_all = true,
                    (_, Some("cancel")) => cancel = true,
                    (_, Some("activate" | "edit")) => finish = true,
                    // Everything else types. Ctrl, Alt and Super never do.
                    _ => {
                        if let Key::Character(value) = key {
                            if !mods.control_key() && !mods.super_key() && !mods.alt_key() {
                                if select_all {
                                    chars.clear();
                                    caret = 0;
                                    select_all = false;
                                }
                                for ch in value.chars().filter(|ch| !ch.is_control()) {
                                    if chars.len() >= 4096 {
                                        break;
                                    }
                                    chars.insert(caret, ch);
                                    caret += 1;
                                }
                            }
                        }
                    }
                }
                text = chars.into_iter().collect();
                if finish {
                    match self.set_editor_text(editor, row, &text) {
                        Ok(()) => editor.cursor = EditorFocus::Row(row),
                        Err(error) => {
                            self.notice = error;
                            editor.cursor = EditorFocus::Text {
                                row,
                                text,
                                caret,
                                select_all,
                            };
                        }
                    }
                } else if cancel {
                    editor.cursor = EditorFocus::Row(row);
                } else {
                    editor.cursor = EditorFocus::Text {
                        row,
                        text,
                        caret,
                        select_all,
                    };
                }
            }
            EditorFocus::Row(mut row) => {
                let rows = self.editor_rows(editor);
                row = row.min(rows.len().saturating_sub(1));
                editor.cursor = EditorFocus::Row(row);
                match action {
                    Some("cancel") => {
                        self.focus = self.restore_row_focus();
                        self.notice.clear();
                    }
                    Some("up") => editor.cursor = EditorFocus::Row(row.saturating_sub(1)),
                    Some("down") => {
                        editor.cursor =
                            EditorFocus::Row((row + 1).min(rows.len().saturating_sub(1)))
                    }
                    Some(step @ ("left" | "right")) => {
                        if let Some(Command::Field(index)) =
                            rows.get(row).map(|row| row.command.clone())
                        {
                            self.step_draft(editor, index, step == "right");
                        }
                    }
                    Some("activate" | "edit") if self.pending.is_none() => {
                        if let Some(action) = rows.get(row).map(|row| row.command.clone()) {
                            self.editor_action(editor, row, action)
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn step_draft(&mut self, editor: &mut Editor, index: usize, right: bool) {
        if let Draft::Fields(values) = &mut editor.draft {
            let kind = &self.controls[editor.control].kind;
            let value = &mut values[index];
            match kind {
                Kind::Bool => *value = right.into(),
                Kind::Choice(choices) => *value = cycle_choice(choices, Some(value), right),
                Kind::Integer { min, max, step } => {
                    *value = value
                        .as_integer()
                        .unwrap_or(*min)
                        .saturating_add(if right { *step } else { -*step })
                        .clamp(*min, *max)
                        .into()
                }
                Kind::Float { min, max, step } => {
                    *value = ((value
                        .as_float()
                        .or_else(|| value.as_integer().map(|v| v as f64))
                        .unwrap_or(*min)
                        + if right { *step } else { -*step })
                    .clamp(*min, *max))
                    .into()
                }
                _ => {}
            }
        }
    }

    fn editor_action(&mut self, editor: &mut Editor, row: usize, action: Command) {
        match action {
            Command::Field(_) | Command::RemoteField(_, _) | Command::Custom => {
                if matches!(editor.draft, Draft::Binding(_)) {
                    editor.cursor = EditorFocus::Capture { row, refused: None };
                } else {
                    let text = self.editor_text(editor, &action);
                    editor.cursor = EditorFocus::Text {
                        row,
                        caret: text.chars().count(),
                        text,
                        select_all: true,
                    };
                }
            }
            Command::Font(value) => editor.draft = Draft::Font(value),
            Command::Theme(value) => editor.draft = Draft::Theme(value),
            Command::Add => match &mut editor.draft {
                Draft::Strings(values) | Draft::Binding(values) => values.push(String::new()),
                Draft::Remote(records) => records.push(Destination {
                    original_id: None,
                    id: String::new(),
                    ssh: String::new(),
                    label: None,
                }),
                _ => {}
            },
            Command::Remove(index) => match &mut editor.draft {
                Draft::Strings(values) | Draft::Binding(values) => {
                    values.remove(index);
                }
                Draft::Remote(records) => {
                    records.remove(index);
                }
                _ => {}
            },
            Command::Earlier(index) | Command::Later(index) => {
                let earlier = matches!(action, Command::Earlier(_));
                let swap = |len: usize| {
                    if earlier {
                        index.saturating_sub(1)
                    } else {
                        (index + 1).min(len.saturating_sub(1))
                    }
                };
                match &mut editor.draft {
                    Draft::Strings(values) | Draft::Binding(values) => {
                        let next = swap(values.len());
                        values.swap(index, next);
                    }
                    Draft::Remote(values) => {
                        let next = swap(values.len());
                        values.swap(index, next);
                    }
                    _ => {}
                }
            }
            Command::Save => match self.editor_edit(editor) {
                Ok(edit) => self.submit(edit),
                Err(error) => self.notice = error,
            },
            Command::Reset => {
                let control = &self.controls[editor.control];
                if matches!(control.kind, Kind::Remote) {
                    self.submit(Edit {
                        changes: Vec::new(),
                        remote: Some((editor.remote_before.clone(), Vec::new())),
                    });
                } else {
                    let changes = control
                        .paths
                        .iter()
                        .map(|path| Change {
                            path: path.clone(),
                            expected: crate::config_document::value_at(&editor.base, path).cloned(),
                            value: None,
                        })
                        .collect();
                    self.submit(Edit {
                        changes,
                        remote: None,
                    });
                }
            }
            Command::ResetAll => {
                let changes = [
                    vec!["spaces".into(), "autosave".into()],
                    vec!["space_autosave".into()],
                ]
                .into_iter()
                .map(|path| Change {
                    expected: crate::config_document::value_at(&editor.base, &path).cloned(),
                    path,
                    value: None,
                })
                .collect();
                self.submit(Edit {
                    changes,
                    remote: None,
                });
            }
            Command::Reload => {
                self.refresh();
                self.edit(editor.control);
                if let Focus::Editing(reloaded) =
                    std::mem::replace(&mut self.focus, Focus::Sections)
                {
                    *editor = reloaded;
                }
                self.notice = "Reloaded; draft discarded".into();
            }
            Command::Cancel => {
                self.focus = self.restore_row_focus();
                self.notice.clear();
            }
        }
        let count = self.editor_rows(editor).len();
        if let EditorFocus::Row(index) = &mut editor.cursor {
            *index = (*index).min(count.saturating_sub(1));
        }
    }

    fn editor_text(&self, editor: &Editor, command: &Command) -> String {
        match (&editor.draft, command) {
            (Draft::Fields(values), Command::Field(index)) => display_value(&values[*index]),
            (
                Draft::Strings(values) | Draft::Ansi(values) | Draft::Binding(values),
                Command::Field(index),
            ) => values[*index].clone(),
            (Draft::Remote(records), Command::RemoteField(index, field)) => match field {
                0 => records[*index].id.clone(),
                1 => records[*index].ssh.clone(),
                _ => records[*index].label.clone().unwrap_or_default(),
            },
            (Draft::Font(value), Command::Custom) => value.clone().unwrap_or_default(),
            (Draft::Theme(value), Command::Custom) => value.clone(),
            _ => String::new(),
        }
    }

    fn set_editor_text(
        &self,
        editor: &mut Editor,
        row: usize,
        text: &str,
    ) -> std::result::Result<(), String> {
        let command = self
            .editor_rows(editor)
            .get(row)
            .map(|row| row.command.clone())
            .ok_or("Edit target disappeared")?;
        match (&mut editor.draft, command) {
            (Draft::Fields(values), Command::Field(index)) => {
                let kind = &self.controls[editor.control].kind;
                values[index] = match kind {
                    Kind::Bool => text
                        .parse::<bool>()
                        .map(Into::into)
                        .map_err(|_| "Use true or false".to_string())?,
                    Kind::Integer { .. } | Kind::ChipWidth => {
                        text.parse::<i64>()
                            .map(Into::into)
                            .map_err(|_| "Enter a whole number".to_string())?
                    }
                    Kind::Float { .. } => text
                        .parse::<f64>()
                        .map(Into::into)
                        .map_err(|_| "Enter a number".to_string())?,
                    _ => text.into(),
                };
            }
            (Draft::Strings(values) | Draft::Ansi(values), Command::Field(index)) => {
                values[index] = text.into()
            }
            (Draft::Remote(records), Command::RemoteField(index, field)) => match field {
                0 => records[index].id = text.into(),
                1 => records[index].ssh = text.into(),
                _ => records[index].label = (!text.is_empty()).then(|| text.into()),
            },
            (Draft::Font(value), Command::Custom) => {
                *value = (!text.is_empty()).then(|| text.into())
            }
            (Draft::Theme(value), Command::Custom) => *value = text.into(),
            _ => return Err("This row is not a text field".into()),
        }
        Ok(())
    }

    fn editor_edit(&self, editor: &Editor) -> std::result::Result<Edit, String> {
        let control = &self.controls[editor.control];
        let values = match &editor.draft {
            Draft::Fields(values) => values.iter().cloned().map(Some).collect::<Vec<_>>(),
            Draft::Strings(values) | Draft::Ansi(values) | Draft::Binding(values) => vec![Some(
                toml::Value::Array(values.iter().cloned().map(Into::into).collect()),
            )],
            Draft::Font(value) => vec![value.clone().map(Into::into)],
            Draft::Theme(value) => vec![(!value.is_empty()).then(|| value.clone().into())],
            Draft::Remote(records) => {
                return Ok(Edit {
                    changes: Vec::new(),
                    remote: Some((editor.remote_before.clone(), records.clone())),
                })
            }
        };
        Ok(Edit {
            changes: control
                .paths
                .iter()
                .zip(values)
                .map(|(path, value)| Change {
                    path: path.clone(),
                    expected: crate::config_document::value_at(&editor.base, path).cloned(),
                    value,
                })
                .collect(),
            remote: None,
        })
    }

    pub fn paste(&mut self, text: &str) {
        if let Focus::Editing(Editor {
            cursor:
                EditorFocus::Text {
                    row: _,
                    text: value,
                    caret,
                    select_all,
                },
            ..
        }) = &mut self.focus
        {
            let mut chars: Vec<_> = value.chars().collect();
            if *select_all {
                chars.clear();
                *caret = 0;
                *select_all = false;
            }
            for ch in text.chars().filter(|ch| !ch.is_control()) {
                if chars.len() >= 4096 {
                    break;
                }
                chars.insert(*caret, ch);
                *caret += 1;
            }
            *value = chars.into_iter().collect();
        }
    }
}

fn display_value(value: &toml::Value) -> String {
    value
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| value.to_string())
}

fn prepare_entry(
    session_prompt: bool,
    restore_prompt: bool,
    rail: &mut crate::space_rail::SpaceRail,
) -> bool {
    if session_prompt || restore_prompt {
        return false;
    }
    rail.leave();
    true
}

/// Live sessions, and the Spaces that own at least one of them.
fn live_counts(snapshot: &prismattyc_mux::Snapshot) -> (usize, usize) {
    let spaces = snapshot
        .sessions
        .iter()
        .filter_map(|session| session.space_id.as_deref())
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    (snapshot.sessions.len(), spaces)
}

fn counts_label(sessions: usize, spaces: usize) -> String {
    let plural =
        |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    format!(
        "{} · {}",
        plural(sessions, "session", "sessions"),
        plural(spaces, "Space", "Spaces")
    )
}

/// Counts from the host's background snapshot cache. It never connects on
/// this thread; with the cache off, the counts stay hidden.
fn host_live_counts(host: &crate::HostState) -> Option<(usize, usize)> {
    (host.server == ServerState::Running)
        .then(|| host.snapshot_client.as_deref()?.fresh())
        .flatten()
        .map(|snapshot| live_counts(&snapshot))
}

pub(super) fn open(host: &mut crate::HostState) {
    if !prepare_entry(
        host.session_prompt.is_some(),
        host.restore_prompt.is_some(),
        &mut host.space_rail,
    ) {
        return;
    }
    let mut panel = match Panel::open(&config::config_path()) {
        Ok(panel) => panel,
        Err(error) => {
            host.config_error = Some(format!("Could not open settings: {error:#}"));
            host.dirty = true;
            return;
        }
    };
    panel.wake = host.ui_wake.clone();
    panel.server_socket = crate::host_mux_socket();
    panel.update_server(&host.server, host.server_busy);
    panel.update_live(host_live_counts(host));
    panel
        .plugins
        .bind(panel.server_socket.clone(), host.ui_wake.clone());
    panel.effective_font = host.font.primary_name().to_string();
    host.palette = None;
    host.theme_picker = None;
    host.transparency = None;
    host.space_picker = None;
    host.move_target = None;
    host.terminal_targets = None;
    host.space_panel = None;
    host.tab_rename = None;
    crate::close_find(&mut host.find);
    host.preedit.text.clear();
    host.preedit.cursor = None;
    host.settings = Some(panel);
    host.context_menu = Some(crate::palette::ContextMenu::new(
        crate::palette::ContextMenuKind::SpaceChip,
    ));
    host.context_menu_target = None;
    host.palette_layout = None;
    host.window.set_title("Prismattyc — settings");
    host.dirty = true;
    host.window.request_redraw();
}

pub(super) use plugins::Command as PluginsCommand;

/// A palette command for the Plugins page: open it and run the command.
pub(super) fn plugins_command(host: &mut crate::HostState, command: PluginsCommand) {
    open_plugins(host);
    if let Some(panel) = host.settings.as_mut() {
        panel.plugins.command(command);
    }
}

pub(super) fn open_plugins(host: &mut crate::HostState) {
    open(host);
    if let Some(panel) = host.settings.as_mut() {
        panel.section = Section::ALL
            .iter()
            .position(|section| *section == Section::Plugins)
            .expect("plug-in section");
        panel.focus = Focus::Rows(0);
        panel.plugins.enter();
        if let Some(menu) = host.context_menu.as_mut() {
            menu.selected = panel.selected();
        }
    }
}

pub(super) fn open_spaces(host: &mut crate::HostState) {
    open(host);
    if let Some(panel) = host.settings.as_mut() {
        panel.section = Section::ALL
            .iter()
            .position(|section| *section == Section::Spaces)
            .expect("spaces section");
        panel.focus = Focus::Sections;
        if let Some(menu) = host.context_menu.as_mut() {
            menu.selected = panel.selected();
        }
    }
}

pub(super) fn select_section(host: &mut crate::HostState, section: usize) {
    let Some(panel) = host.settings.as_mut() else {
        return;
    };
    panel.select_section(section);
    if let Some(menu) = host.context_menu.as_mut() {
        menu.selected = panel.selected();
    }
    host.dirty = true;
    host.window.request_redraw();
}

pub(super) fn activate(host: &mut crate::HostState, index: usize) -> Option<crate::Dispatch> {
    let panel = host.settings.as_mut()?;
    panel.activate(index);
    let open_config = panel.take_open_config_request();
    if open_config {
        crate::close_context_menu(host);
    } else if let Some(menu) = host.context_menu.as_mut() {
        menu.selected = panel.selected();
    }
    follow_up(host);
    host.dirty = true;
    host.window.request_redraw();
    Some(if open_config {
        crate::Dispatch::OpenConfig
    } else {
        crate::Dispatch::Handled
    })
}

pub(super) fn follow_up(host: &mut crate::HostState) {
    let Some(panel) = host.settings.as_mut() else {
        return;
    };
    if let Some(action) = panel.server_request.take() {
        host.server_card_request = Some(action);
    }
    if panel.plugins.take_restart_request() {
        crate::close_context_menu(host);
        host.toast_update_action = Some(crate::update_flow::Action::StartOneConfirm);
    }
}

/// Choose Restart now on the open Plug-ins page (the Linux window tests use this).
#[cfg(all(test, target_os = "linux"))]
pub(super) fn choose_plugin_restart(host: &mut crate::HostState) {
    if let Some(panel) = host.settings.as_mut() {
        panel.plugins.request_restart();
    }
}

/// The settings and text-field actions for a key under the default keymap
/// (tests).
#[cfg(test)]
fn default_actions(
    key: &Key,
    mods: ModifiersState,
    repeat: bool,
) -> (Option<&'static str>, Option<&'static str>) {
    use crate::keybind::{default_overlay_action_with, Context, Fact, Facts};
    let facts = Facts::default().with(Fact::Repeat, repeat);
    (
        default_overlay_action_with(Context::Settings, key, mods, facts),
        default_overlay_action_with(Context::Text, key, mods, facts),
    )
}

pub(super) fn handle_key(
    host: &mut crate::HostState,
    event: &winit::event::KeyEvent,
) -> Option<crate::Dispatch> {
    host.settings.as_ref()?;
    let logical = crate::palette::typed_character_key(
        &crate::overlay_key(event),
        &event.logical_key,
        event.text.as_deref(),
        host.modifiers,
    );
    let actions = (
        crate::overlay_action(host, crate::keybind::Context::Settings, event),
        crate::text_action(host, event),
    );
    let panel = host.settings.as_mut()?;
    let (close, dispatch) =
        match panel.input_key_resolved(&logical, host.modifiers, event.repeat, actions) {
            InputResult::Paste => {
                if let Ok(text) =
                    crate::clipboard_open::open().and_then(|mut clipboard| clipboard.get_text())
                {
                    panel.paste(&text);
                }
                (false, crate::Dispatch::Handled)
            }
            InputResult::Close => (true, crate::Dispatch::Handled),
            InputResult::OpenConfig => (true, crate::Dispatch::OpenConfig),
            InputResult::Consumed => (false, crate::Dispatch::Handled),
        };
    if close {
        crate::close_context_menu(host);
    } else if let Some(menu) = host.context_menu.as_mut() {
        menu.selected = panel.selected();
    }
    follow_up(host);
    host.dirty = true;
    host.window.request_redraw();
    Some(dispatch)
}

pub(super) fn poll(host: &mut crate::HostState) {
    // Clone the cached snapshot only while the Multiplexer page is showing.
    let live = host
        .settings
        .as_ref()
        .is_some_and(Panel::on_mux)
        .then(|| host_live_counts(host))
        .flatten();
    let Some(panel) = host.settings.as_mut() else {
        return;
    };
    let font_changed = panel.effective_font != host.font.primary_name();
    if font_changed {
        panel.effective_font = host.font.primary_name().to_string();
    }
    let mut server_changed = panel.update_server(&host.server, host.server_busy);
    server_changed |= panel.update_live(live);
    if server_changed {
        host.palette_layout = None;
    }
    let (changed, disabled) = panel.poll();
    if disabled {
        crate::close_context_menu(host);
        crate::space_panel::settings(host);
        return;
    }
    if let Some(menu) = host.context_menu.as_mut() {
        menu.selected = panel.selected();
    }
    if changed || font_changed || server_changed {
        host.dirty = true;
        host.window.request_redraw();
    }
}

#[cfg(test)]
mod tests;

fn format_toml_value(value: &toml::Value) -> String {
    match value {
        toml::Value::String(text) => text.clone(),
        toml::Value::Float(num) => {
            let rounded = (*num * 10_000.0).round() / 10_000.0;
            if rounded.fract() == 0.0 {
                format!("{rounded:.1}")
            } else {
                format!("{rounded}")
            }
        }
        toml::Value::Array(items) => format!("{} entries", items.len()),
        other => other.to_string(),
    }
}

fn format_rgb(rgb: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2])
}

fn parse_hex_rgb(value: &str) -> Option<[u8; 3]> {
    let hex = value.trim().strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some([r, g, b])
}

fn theme_color_for_key(theme: &crate::theme::Theme, key: &str) -> Option<[u8; 3]> {
    match key.strip_prefix("theme_overrides.")? {
        "default_fg" => Some(theme.default_fg),
        "default_bg" => Some(theme.default_bg),
        "chrome_fg" => Some(theme.chrome_fg),
        "chrome_bg" => Some(theme.chrome_bg),
        "tab_active_bg" => Some(theme.tab_active_bg),
        "pane_backdrop" => Some(theme.pane_backdrop),
        "pane_border" => Some(theme.pane_border),
        "overlay_bg" => Some(theme.overlay_bg),
        "unseen_badge" => Some(theme.unseen_badge),
        "mail_letter" => Some(theme.mail_letter),
        "active_badge" => Some(theme.active_badge),
        "attention_badge" => Some(theme.attention_badge),
        _ => None,
    }
}
