//! Pure command-palette state and keyboard behavior (design direction C):
//! a query row, filter chips, a RECENT section, a MATCHES section, and a
//! detail box for the selected row. No pixels here; `raster.rs` paints the
//! [`PaletteView`] this module builds.

use super::keybind::{Action, ActionGroup, KeyMap};
use super::{config, resolve_editor_command};
use std::path::Path;
use winit::keyboard::{Key, ModifiersState, NamedKey};

/// Escape as winit reports it: the named key, or the control character some
/// input sources deliver as text.
pub(crate) fn is_escape(key: &Key) -> bool {
    match key {
        Key::Named(NamedKey::Escape) => true,
        Key::Character(text) => text.as_str() == "\u{1b}",
        _ => false,
    }
}

/// Most recent actions kept for the RECENT section.
pub const RECENT_CAP: usize = 5;
/// File name under the prismattyc data dir that persists the recents.
pub const RECENT_FILE: &str = "palette-recent.json";
/// List rows a PageUp/PageDown jumps over; also the tallest list the panel
/// shows before it scrolls.
pub const PAGE_ROWS: usize = 12;

/// The result of handling one key while the command palette is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteVerdict {
    /// No palette was open and this event belongs to another modal or the PTY.
    NotHandled,
    /// The key was handled without changing palette mode.
    Consumed,
    /// Close the palette without running an action.
    Close,
    /// Run the selected action.
    Run(Action),
}

/// One selectable row: a single action, or a family that asks for a digit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteEntry {
    Action(Action),
    /// `select_tab_1..9` collapsed; Enter, then a digit 1–9.
    SelectTabFamily,
    /// `layout_2..9` collapsed; Enter, then a digit 2–9.
    LayoutFamily,
}

impl PaletteEntry {
    /// The action that stands in for the entry (group, chord column).
    fn representative(self) -> Action {
        match self {
            PaletteEntry::Action(action) => action,
            PaletteEntry::SelectTabFamily => Action::SelectTab(1),
            PaletteEntry::LayoutFamily => Action::Layout(2),
        }
    }

    /// Raw `snake_case` action identifier or collapsed family pattern.
    pub fn name(self) -> String {
        match self {
            PaletteEntry::Action(action) => action.name(),
            PaletteEntry::SelectTabFamily => "select_tab_1…9".into(),
            PaletteEntry::LayoutFamily => "layout_2…9".into(),
        }
    }

    /// Human-readable display title for the name column and detail box.
    pub fn title(self) -> String {
        match self {
            PaletteEntry::Action(action) => action.title(),
            PaletteEntry::SelectTabFamily => "Select tab 1…9".into(),
            PaletteEntry::LayoutFamily => "Layout 2…9".into(),
        }
    }

    /// Description column text and the detail-box description.
    pub fn describe(self) -> String {
        match self {
            PaletteEntry::Action(Action::OpenConfig) => {
                let visual = std::env::var("VISUAL").ok();
                let editor = std::env::var("EDITOR").ok();
                let command = resolve_editor_command(visual.as_deref(), editor.as_deref());
                format!(
                    "edit the config file — {} {}",
                    command.program,
                    config::config_path().display()
                )
            }
            PaletteEntry::Action(action) => action.describe(),
            PaletteEntry::SelectTabFamily => "select a tab by number".into(),
            PaletteEntry::LayoutFamily => "even N-column layout, N = 2…9".into(),
        }
    }

    /// Filter chip the entry belongs to.
    pub fn group(self) -> ActionGroup {
        self.representative().group()
    }

    /// The `[keys]` name shown in the detail box.
    pub fn config_key(self) -> String {
        match self {
            PaletteEntry::Action(action) => action.name(),
            PaletteEntry::SelectTabFamily => "select_tab_N".into(),
            PaletteEntry::LayoutFamily => "layout_N".into(),
        }
    }

    /// Detail-box sentence: description plus the action's note.
    pub fn detail_text(self) -> String {
        let note = self.representative().note();
        match note {
            Some(note) => format!("{}. {note}", self.describe()),
            None => format!("{}.", self.describe()),
        }
    }

    /// Chord column: aliases joined by ` · `; families show the digit range.
    /// Empty when unbound so the shortcut column stays blank.
    pub fn chord_label(self, keymap: &KeyMap) -> String {
        let label = keymap.palette_label(self.representative());
        if label.is_empty() {
            return String::new();
        }
        match self {
            PaletteEntry::Action(_) => label,
            PaletteEntry::SelectTabFamily => digit_range(&label, '1'),
            PaletteEntry::LayoutFamily => digit_range(&label, '2'),
        }
    }

    /// The action a digit selects after Enter on a family row.
    pub fn digit_action(self, digit: char) -> Option<Action> {
        let n = digit.to_digit(10)?;
        let n = u8::try_from(n).ok()?;
        match self {
            PaletteEntry::SelectTabFamily if (1..=9).contains(&n) => Some(Action::SelectTab(n)),
            PaletteEntry::LayoutFamily if (2..=9).contains(&n) => Some(Action::Layout(n)),
            _ => None,
        }
    }
}

/// `C-S-1` → `C-S-1…9`; `C-S-F2` → `C-S-F2…9`. Leaves other labels alone.
fn digit_range(label: &str, first: char) -> String {
    let mut out = String::new();
    for chord in label.split(" · ") {
        if !out.is_empty() {
            out.push_str(" · ");
        }
        match chord.strip_suffix(first) {
            Some(prefix) => {
                out.push_str(prefix);
                out.push(first);
                out.push_str("…9");
            }
            None => out.push_str(chord),
        }
    }
    out
}

/// Visual affordance painted on the right side of a settings row in place of
/// a bare verb label (`Cycle` / `Enter`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowControl {
    /// Compact ON / OFF toggle pill for boolean settings.
    Toggle { on: bool },
    /// Segmented choice pill (e.g. `bars | sidebar`) with the active option highlighted.
    Segmented {
        options: Vec<String>,
        active: Option<usize>,
    },
    /// Compact numeric stepper (`− value +`) for integer, float, and chip-width settings.
    Stepper { value: String },
}

/// One row displayed by the command palette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteRow {
    pub entry: PaletteEntry,
    pub name: String,
    pub describe: String,
    pub chord_label: String,
    pub full_width: bool,
    /// Actions are focusable. Detail and status lines are information only:
    /// they are painted but never selected, hovered or chosen.
    pub kind: RowKind,
    /// Optional color swatches (1 for a single color, 2 for a fg/bg pair)
    /// painted at the start of the middle value column.
    pub swatches: [Option<[u8; 3]>; 2],
    /// Optional visual control affordance painted on the right side of the row.
    pub control: Option<RowControl>,
}

/// What a palette row is. Only [`RowKind::Action`] takes focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RowKind {
    #[default]
    Action,
    /// A label and value, or a line of explanation, in the details block.
    Detail,
    /// A status badge with its tone. The row name is the badge text and the
    /// description is the muted line beside it.
    Status(StatusTone),
}

impl RowKind {
    #[must_use]
    pub fn focusable(self) -> bool {
        matches!(self, RowKind::Action)
    }
}

/// Tone of a status badge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusTone {
    /// Up to date, restarted.
    Good,
    /// Update available, restart postponed.
    Notice,
    /// The operation failed.
    Failed,
}

impl PaletteRow {
    fn new(entry: PaletteEntry, keymap: &KeyMap) -> Self {
        PaletteRow {
            entry,
            name: entry.title(),
            describe: entry.describe(),
            chord_label: entry.chord_label(keymap),
            full_width: false,
            kind: RowKind::Action,
            swatches: [None, None],
            control: None,
        }
    }

    /// A plain row for pickers that reuse the palette panel (spaces).
    #[must_use]
    pub fn plain(name: String, describe: String, chord_label: String) -> Self {
        PaletteRow {
            entry: PaletteEntry::Action(Action::OpenSpace),
            name,
            describe,
            chord_label,
            full_width: false,
            kind: RowKind::Action,
            swatches: [None, None],
            control: None,
        }
    }

    /// Attach one or two RGB swatches painted ahead of the value column.
    #[must_use]
    pub fn with_swatches(mut self, swatches: [Option<[u8; 3]>; 2]) -> Self {
        self.swatches = swatches;
        self
    }

    /// Attach a visual control affordance painted on the right side of the row.
    #[must_use]
    pub fn with_control(mut self, control: Option<RowControl>) -> Self {
        self.control = control;
        self
    }

    /// A non-focusable detail line: `label` muted, `value` beside it.
    #[must_use]
    pub fn detail(label: String, value: String) -> Self {
        PaletteRow {
            full_width: value.is_empty(),
            kind: RowKind::Detail,
            ..Self::plain(label, value, String::new())
        }
    }

    /// A non-focusable status badge with an optional muted line beside it.
    #[must_use]
    pub fn status(tone: StatusTone, badge: String, line: String) -> Self {
        PaletteRow {
            kind: RowKind::Status(tone),
            ..Self::plain(badge, line, String::new())
        }
    }
}

/// Contextual live preview shown above the detail card in short Full Settings sections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PalettePreview {
    /// Monospace font specimen (for example `0O 1Il {} [] != ->`).
    FontSpecimen { label: String, specimen: String },
    /// Live color swatch strip (for example theme colors or 16 ANSI palette colors).
    ColorSwatches {
        label: String,
        swatches: Vec<([u8; 3], String)>,
    },
}

/// Detail box for the selected row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteDetail {
    pub name: String,
    pub text: String,
    pub chords: String,
    pub config_key: String,
    /// When set, painted directly as the metadata line in the detail card
    /// instead of formatting `chords` and `config_key` as a keybinding line.
    pub meta_line: Option<String>,
    /// Optional contextual live preview rendered in the open area above the detail card.
    pub preview: Option<PalettePreview>,
}

/// What the palette shows for the current query, chip, and recents.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PaletteView {
    pub recent: Vec<PaletteRow>,
    pub matches: Vec<PaletteRow>,
}

impl PaletteView {
    /// Rows in selection order: recents first, then matches.
    #[must_use]
    pub fn len(&self) -> usize {
        self.recent.len() + self.matches.len()
    }

    #[must_use]
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Row at a selection index.
    #[must_use]
    pub fn row(&self, index: usize) -> Option<&PaletteRow> {
        if index < self.recent.len() {
            self.recent.get(index)
        } else {
            self.matches.get(index - self.recent.len())
        }
    }

    /// Detail box for the row at `index`.
    #[must_use]
    pub fn detail(&self, index: usize) -> Option<PaletteDetail> {
        let row = self.row(index)?;
        let chords = if row.chord_label.is_empty() {
            "unbound".into()
        } else {
            row.chord_label.clone()
        };
        Some(PaletteDetail {
            name: row.name.clone(),
            text: row.entry.detail_text(),
            chords,
            config_key: row.entry.config_key(),
            meta_line: None,
            preview: None,
        })
    }
}

/// State for the command palette.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Palette {
    pub query: String,
    pub selected: usize,
    /// First visible list line. Independent of `selected` so hover does not
    /// jump a scrolled window.
    pub scroll: usize,
    /// Sub-row wheel distance, in thousandths of a physical pixel.
    wheel_remainder_milli_px: i64,
    /// `None` is the All chip.
    pub filter: Option<ActionGroup>,
    /// Enter was pressed on a family row; the next digit picks the member.
    pub awaiting_digit: Option<PaletteEntry>,
    /// Most recent first, concrete actions only.
    pub recent: Vec<Action>,
    /// Graphite chrome lists `transparency`. Classic palettes leave it out.
    pub show_graphite: bool,
}

impl Palette {
    /// Create a palette that shows `recent` (most recent first).
    #[must_use]
    pub fn with_recent(recent: Vec<Action>) -> Self {
        Palette {
            recent,
            ..Self::default()
        }
    }

    /// Chip labels in order: All, then every group.
    #[must_use]
    pub fn chip_labels() -> Vec<&'static str> {
        let mut labels = vec!["All"];
        labels.extend(ActionGroup::ALL.iter().map(|group| group.label()));
        labels
    }

    /// Context-aware footer hint. Filter keys are shown once on the chip bar.
    #[must_use]
    pub fn footer(&self) -> &'static str {
        match self.awaiting_digit {
            Some(PaletteEntry::SelectTabFamily) => "press the tab digit 1–9 · Esc back",
            Some(PaletteEntry::LayoutFamily) => "press the column count 2–9 · Esc back",
            _ => "Enter run · Esc close · ↑↓/wheel move",
        }
    }

    /// Index of the selected chip (0 = All).
    #[must_use]
    pub fn chip_index(&self) -> usize {
        match self.filter {
            None => 0,
            Some(group) => {
                1 + ActionGroup::ALL
                    .iter()
                    .position(|candidate| *candidate == group)
                    .unwrap_or(0)
            }
        }
    }

    /// Select a filter by its painted chip index (0 = All).
    pub fn select_filter(&mut self, index: usize) -> bool {
        let filter = match index {
            0 => None,
            n => match ActionGroup::ALL.get(n - 1) {
                Some(group) => Some(*group),
                None => return false,
            },
        };
        if self.filter == filter {
            return false;
        }
        self.filter = filter;
        self.selected = 0;
        self.scroll = 0;
        self.wheel_remainder_milli_px = 0;
        self.awaiting_digit = None;
        true
    }

    /// Cycle the chip: All → Panes → … → View & Edit → All.
    pub fn cycle_filter(&mut self, direction: isize) {
        let count = ActionGroup::ALL.len() + 1;
        let index = self.chip_index();
        let next = if direction < 0 {
            (index + count - 1) % count
        } else {
            (index + 1) % count
        };
        let changed = self.select_filter(next);
        debug_assert!(changed);
    }

    /// Every selectable entry in documentation order, families collapsed.
    fn entries(graphite: bool) -> Vec<PaletteEntry> {
        let mut entries = Vec::new();
        for action in Action::all() {
            if excluded(action, graphite) {
                continue;
            }
            match action {
                Action::SelectTab(1) => entries.push(PaletteEntry::SelectTabFamily),
                Action::SelectTab(_) => {}
                Action::Layout(2) => entries.push(PaletteEntry::LayoutFamily),
                Action::Layout(_) => {}
                other => entries.push(PaletteEntry::Action(other)),
            }
        }
        entries
    }

    fn passes(&self, entry: PaletteEntry, query: &[char]) -> Option<MatchScore> {
        if self.filter.is_some_and(|group| entry.group() != group) {
            return None;
        }
        let title = folded(&entry.title());
        let key = folded(&entry.name());
        let config_key = folded(&entry.config_key());
        let describe = folded(&entry.describe());
        match_score(query, &title, &describe)
            .into_iter()
            .chain(match_score(query, &key, &[]))
            .chain(match_score(query, &config_key, &[]))
            .max()
    }

    /// Return the sections for the current query, chip, and recents.
    #[must_use]
    pub fn view(&self, keymap: &KeyMap) -> PaletteView {
        let query = folded(&self.query);
        let recent = self
            .recent
            .iter()
            .copied()
            .filter(|action| !excluded(*action, self.show_graphite))
            .map(PaletteEntry::Action)
            .filter(|entry| self.passes(*entry, &query).is_some())
            .take(RECENT_CAP)
            .map(|entry| PaletteRow::new(entry, keymap))
            .collect();

        let mut ranked = Vec::new();
        for (order, entry) in Self::entries(self.show_graphite).into_iter().enumerate() {
            if let Some(score) = self.passes(entry, &query) {
                ranked.push((score, order, entry));
            }
        }
        ranked.sort_by(
            |(left_score, left_order, _), (right_score, right_order, _)| {
                right_score
                    .cmp(left_score)
                    .then_with(|| left_order.cmp(right_order))
            },
        );
        let matches = ranked
            .into_iter()
            .map(|(_, _, entry)| PaletteRow::new(entry, keymap))
            .collect();
        PaletteView { recent, matches }
    }

    /// Handle one key event under the default keymap (tests).
    #[cfg(test)]
    #[must_use]
    pub fn key(
        &mut self,
        key: &Key,
        mods: ModifiersState,
        action: Option<Action>,
        keymap: &KeyMap,
    ) -> PaletteVerdict {
        use crate::keybind::{default_overlay_action, default_overlay_action_with, Context, Fact};
        let facts = crate::keybind::Facts::default()
            .with(Fact::FamilyCollapsed, self.awaiting_digit.is_some());
        let overlay = default_overlay_action_with(Context::Palette, key, mods, facts);
        let text = default_overlay_action(Context::Text, key, mods);
        self.key_resolved(key, mods, action, (overlay, text), keymap)
    }

    /// Handle one key event. `action` is the global key table's verdict, so
    /// a user-bound `palette_filter_next` works too; `overlay` and `text`
    /// are the palette and text-field contexts' actions for the event.
    #[must_use]
    pub fn key_resolved(
        &mut self,
        key: &Key,
        mods: ModifiersState,
        action: Option<Action>,
        (overlay, text): (Option<&str>, Option<&str>),
        keymap: &KeyMap,
    ) -> PaletteVerdict {
        match action {
            Some(Action::PaletteFilterNext) => {
                self.cycle_filter(1);
                return PaletteVerdict::Consumed;
            }
            Some(Action::PaletteFilterPrev) => {
                self.cycle_filter(-1);
                return PaletteVerdict::Consumed;
            }
            _ => {}
        }
        // The filter chips move even while a family waits for its digit.
        match overlay {
            Some("filter_next") => {
                self.cycle_filter(1);
                return PaletteVerdict::Consumed;
            }
            Some("filter_prev") => {
                self.cycle_filter(-1);
                return PaletteVerdict::Consumed;
            }
            _ => {}
        }
        if self.awaiting_digit.is_some() && overlay == Some("cancel") {
            self.awaiting_digit = None;
            return PaletteVerdict::Consumed;
        }
        if self.awaiting_digit.is_none() {
            match overlay {
                Some("cancel") => return PaletteVerdict::Close,
                Some("run") => return self.activate_selected(keymap),
                Some("up") => return self.move_selection(-1, keymap),
                Some("down") => return self.move_selection(1, keymap),
                Some("page_up") => return self.page_selection(-1, keymap),
                Some("page_down") => return self.page_selection(1, keymap),
                Some("first") => {
                    self.selected = 0;
                    return PaletteVerdict::Consumed;
                }
                Some("last") => {
                    let count = self.view(keymap).len();
                    self.selected = count.saturating_sub(1);
                    return PaletteVerdict::Consumed;
                }
                _ => {}
            }
        } else if overlay.is_some() {
            return PaletteVerdict::Consumed;
        }
        // Everything else edits the query. Ctrl, Alt and Super never do.
        if mods.control_key() || mods.alt_key() || mods.super_key() {
            return PaletteVerdict::Consumed;
        }
        if self.awaiting_digit.is_none() && text == Some("delete_back") {
            self.query.pop();
            self.clamp(keymap);
            return PaletteVerdict::Consumed;
        }
        if let Some(family) = self.awaiting_digit {
            if let Key::Character(text) = key {
                if let Some(action) = text.chars().find_map(|c| family.digit_action(c)) {
                    self.awaiting_digit = None;
                    return PaletteVerdict::Run(action);
                }
            }
            return PaletteVerdict::Consumed;
        }
        let typed: Option<String> = match key {
            Key::Character(text) => Some(text.chars().filter(|c| !c.is_control()).collect()),
            Key::Named(NamedKey::Space) => Some(" ".into()),
            _ => None,
        };
        if let Some(typed) = typed.filter(|typed| !typed.is_empty()) {
            self.query.push_str(&typed);
            self.selected = 0;
            self.scroll = 0;
            self.wheel_remainder_milli_px = 0;
        }
        PaletteVerdict::Consumed
    }

    /// Handle the selected row as Enter does, including collapsed action families.
    #[must_use]
    pub fn activate_selected(&mut self, keymap: &KeyMap) -> PaletteVerdict {
        if self.awaiting_digit.is_some() {
            return PaletteVerdict::Consumed;
        }
        let view = self.view(keymap);
        match view.row(self.selected).map(|row| row.entry) {
            Some(PaletteEntry::Action(action)) => PaletteVerdict::Run(action),
            Some(family) => {
                self.awaiting_digit = Some(family);
                PaletteVerdict::Consumed
            }
            None => PaletteVerdict::Consumed,
        }
    }

    /// Move the selected row by accumulated wheel distance without wrapping.
    /// Positive deltas are upward, matching winit's wheel direction.
    pub fn scroll_by_wheel(
        &mut self,
        delta_milli_px: i64,
        row_pitch_px: usize,
        keymap: &KeyMap,
    ) -> bool {
        if row_pitch_px == 0 || delta_milli_px == 0 {
            return false;
        }
        let row_distance = (row_pitch_px as i64).saturating_mul(1_000).max(1);
        self.wheel_remainder_milli_px =
            self.wheel_remainder_milli_px.saturating_add(delta_milli_px);
        let rows = self.wheel_remainder_milli_px / row_distance;
        if rows == 0 {
            return false;
        }
        self.wheel_remainder_milli_px %= row_distance;

        let count = self.view(keymap).len();
        if count == 0 {
            return false;
        }
        let last = count.saturating_sub(1) as i128;
        let next = (self.selected.min(count - 1) as i128 - rows as i128).clamp(0, last) as usize;
        self.awaiting_digit = None;
        if next == self.selected {
            return false;
        }
        self.selected = next;
        true
    }

    fn clamp(&mut self, keymap: &KeyMap) {
        let count = self.view(keymap).len();
        self.selected = self.selected.min(count.saturating_sub(1));
    }

    fn move_selection(&mut self, direction: isize, keymap: &KeyMap) -> PaletteVerdict {
        let count = self.view(keymap).len();
        if count == 0 {
            return PaletteVerdict::Consumed;
        }
        self.selected %= count;
        self.selected = if direction < 0 {
            (self.selected + count - 1) % count
        } else {
            (self.selected + 1) % count
        };
        PaletteVerdict::Consumed
    }

    fn page_selection(&mut self, direction: isize, keymap: &KeyMap) -> PaletteVerdict {
        let count = self.view(keymap).len();
        if count == 0 {
            return PaletteVerdict::Consumed;
        }
        self.selected = self.selected.min(count - 1);
        if direction < 0 {
            self.selected = self.selected.saturating_sub(PAGE_ROWS);
        } else {
            self.selected = self.selected.saturating_add(PAGE_ROWS).min(count - 1);
        }
        PaletteVerdict::Consumed
    }
}

/// Character to type into the palette query.
///
/// Shifted glyphs (`_`, `$`, `A`) come from `logical` / `text`. Chord
/// lookup still uses `unshifted` (`key_without_modifiers`).
pub(crate) fn typed_character_key(
    unshifted: &Key,
    logical: &Key,
    text: Option<&str>,
    mods: ModifiersState,
) -> Key {
    if mods.control_key() || mods.alt_key() || mods.super_key() {
        return unshifted.clone();
    }
    if matches!(unshifted, Key::Character(_)) {
        if let Some(text) = text {
            if text.chars().any(|character| !character.is_control()) {
                return Key::Character(text.into());
            }
        }
        return logical.clone();
    }
    unshifted.clone()
}

/// Actions that never enter the RECENT list: the palette's own controls.
#[must_use]
pub fn recordable(action: Action) -> bool {
    !matches!(
        action,
        Action::CommandPalette | Action::PaletteFilterNext | Action::PaletteFilterPrev
    )
}

/// Move `action` to the front of `recent`, dropping duplicates; keep
/// [`RECENT_CAP`] entries. Returns whether the list changed.
pub fn push_recent(recent: &mut Vec<Action>, action: Action) -> bool {
    if !recordable(action) {
        return false;
    }
    if recent.first() == Some(&action) {
        return false;
    }
    recent.retain(|candidate| *candidate != action);
    recent.insert(0, action);
    recent.truncate(RECENT_CAP);
    true
}

/// Read the recents file: a JSON array of action names, most recent first.
/// Unknown names are dropped; a missing or malformed file is empty.
#[must_use]
pub fn load_recent(path: &Path) -> Vec<Action> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(names) = serde_json::from_str::<Vec<String>>(&raw) else {
        return Vec::new();
    };
    let mut recent = Vec::new();
    for name in names {
        if let Some(action) = Action::from_name(&name) {
            if recordable(action) && !recent.contains(&action) {
                recent.push(action);
            }
        }
    }
    recent.truncate(RECENT_CAP);
    recent
}

/// Write the recents file (creates the directory).
pub fn save_recent(path: &Path, recent: &[Action]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let names: Vec<String> = recent.iter().map(|action| action.name()).collect();
    let json = serde_json::to_string(&names).map_err(std::io::Error::other)?;
    std::fs::write(path, json)
}

/// Palette overlay over saved spaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpacePickerKind {
    Open,
    Delete,
    MovePane,
    MoveSession,
    /// Running Spaces on an SSH destination (issue #24).
    Remote,
    /// Live pmux sessions to bring into a Space as a tab.
    Attach,
}

/// One saved space shown in the picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpacePickerRow {
    pub name: String,
    pub sessions: usize,
    pub saved_at_unix: u64,
}

/// Where a pointer event landed on the Spaces dropdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpaceMenuTarget {
    /// A space row. The index is the ranked row, matching keyboard selection.
    Row(usize),
    /// The search field.
    Query,
    /// Panel chrome that is not a row or the search field.
    Inside,
    /// Anywhere outside the panel.
    Outside,
}

/// Filter/select/confirm state for open_space, delete_space, and
/// move_pane_to_space.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpacePicker {
    pub kind: SpacePickerKind,
    pub query: String,
    pub selected: usize,
    /// First visible list line. Independent of `selected`.
    pub scroll: usize,
    /// When set, Enter confirms delete of this name.
    pub confirm: Option<String>,
    pub status: Option<String>,
    /// The search field has the caret. Opening the menu focuses it.
    pub query_focused: bool,
    /// Sub-row wheel distance, in thousandths of a physical pixel.
    wheel_remainder_milli_px: i64,
}

/// Result of a key while a space picker is open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpacePickerVerdict {
    Consumed,
    Close,
    Open(String),
    Deleted(String),
    Move(String),
    /// Shift+Enter on an attach row: open it in a new Space.
    OpenNewSpace(String),
    /// Enter again on a row that asked for confirmation (not Delete).
    Confirmed(String),
}

/// Shared keyboard state for the chip and pane context menus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextMenuKind {
    SpaceChip,
    Pane,
    /// Sidebar / vertical-rail space row (issue #181).
    RailSpace,
    /// Sidebar session (tab) row (issue #181).
    RailSession,
    /// Sidebar session row when the tab has only one pane (#181).
    RailSessionSolo,
    /// Sidebar pane row under a session (issue #181).
    RailPane,
    /// Named host tab row in the sidebar.
    RailTab,
    /// Right-click on the sidebar's + New tab button.
    NewTab,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextMenu {
    pub kind: ContextMenuKind,
    pub selected: usize,
    /// A destructive item that needs a second Enter.
    pub confirm: Option<usize>,
    /// Which opening this is: every menu made gets its own number, so a
    /// menu replacing another of the same kind is still a new dialog.
    pub opening: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextMenuVerdict {
    Consumed,
    Close,
    Activate(usize),
    Confirm(usize),
}

impl ContextMenu {
    #[must_use]
    pub fn new(kind: ContextMenuKind) -> Self {
        static OPENINGS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self {
            kind,
            selected: 0,
            confirm: None,
            opening: OPENINGS.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        }
    }

    /// Handle one key under the default keymap (tests).
    #[cfg(test)]
    #[must_use]
    pub fn key(&mut self, key: &Key, mods: ModifiersState, row_count: usize) -> ContextMenuVerdict {
        let overlay =
            crate::keybind::default_overlay_action(crate::keybind::Context::Menu, key, mods);
        self.key_resolved(overlay, row_count)
    }

    /// Handle one key. `overlay` is the menu context's action for it; any
    /// other key is swallowed while the menu is open.
    #[must_use]
    pub fn key_resolved(&mut self, overlay: Option<&str>, row_count: usize) -> ContextMenuVerdict {
        // Cancel always dismisses: an empty menu must not trap the user.
        if overlay == Some("cancel") {
            return ContextMenuVerdict::Close;
        }
        if row_count == 0 {
            return ContextMenuVerdict::Consumed;
        }
        match overlay {
            Some("first") => {
                self.confirm = None;
                self.selected = 0;
                ContextMenuVerdict::Consumed
            }
            Some("last") => {
                self.confirm = None;
                self.selected = row_count - 1;
                ContextMenuVerdict::Consumed
            }
            Some("up") => {
                self.confirm = None;
                self.selected = (self.selected + row_count - 1) % row_count;
                ContextMenuVerdict::Consumed
            }
            Some("down") => {
                self.confirm = None;
                self.selected = (self.selected + 1) % row_count;
                ContextMenuVerdict::Consumed
            }
            Some("activate") => {
                if self.confirm == Some(self.selected) {
                    // Activation reads this flag before it closes the menu.
                    ContextMenuVerdict::Confirm(self.selected)
                } else {
                    ContextMenuVerdict::Activate(self.selected)
                }
            }
            _ => ContextMenuVerdict::Consumed,
        }
    }
}

impl SpacePicker {
    #[must_use]
    pub fn new(kind: SpacePickerKind) -> Self {
        Self {
            kind,
            query: String::new(),
            selected: 0,
            scroll: 0,
            confirm: None,
            status: None,
            query_focused: true,
            wheel_remainder_milli_px: 0,
        }
    }

    /// Move the keyboard highlight onto a hovered row. The scroll window
    /// stays put; the hovered row is already on screen.
    pub fn hover_row(&mut self, row: usize) -> bool {
        if self.selected == row {
            return false;
        }
        self.confirm = None;
        self.selected = row;
        true
    }

    /// One click. A row acts as Enter. The search field takes focus.
    /// A click outside the panel closes the menu.
    #[must_use]
    pub fn pointer(
        &mut self,
        target: SpaceMenuTarget,
        spaces: &[SpacePickerRow],
    ) -> SpacePickerVerdict {
        match target {
            SpaceMenuTarget::Outside => SpacePickerVerdict::Close,
            SpaceMenuTarget::Query => {
                self.query_focused = true;
                self.confirm = None;
                SpacePickerVerdict::Consumed
            }
            SpaceMenuTarget::Inside => SpacePickerVerdict::Consumed,
            SpaceMenuTarget::Row(index) => {
                if index >= self.ranked(spaces).len() {
                    return SpacePickerVerdict::Consumed;
                }
                // A second click on the armed delete row confirms it. A click
                // on a different row arms that row instead.
                if self.confirm.is_some() && self.selected == index {
                    return self.activate_selected(spaces);
                }
                self.confirm = None;
                self.selected = index;
                self.query_focused = true;
                self.activate_selected(spaces)
            }
        }
    }

    /// Scroll the fixed list. Positive deltas move toward the first row,
    /// matching winit's wheel direction. The panel does not resize, and the
    /// highlight stays inside the visible window so layout will not undo
    /// the scroll.
    pub fn scroll_by_wheel(
        &mut self,
        delta_milli_px: i64,
        row_pitch_px: usize,
        visible_lines: usize,
        row_count: usize,
    ) -> bool {
        if row_pitch_px == 0 || delta_milli_px == 0 || row_count == 0 || visible_lines == 0 {
            return false;
        }
        let row_distance = (row_pitch_px as i64).saturating_mul(1_000).max(1);
        self.wheel_remainder_milli_px =
            self.wheel_remainder_milli_px.saturating_add(delta_milli_px);
        let steps = self.wheel_remainder_milli_px / row_distance;
        if steps == 0 {
            return false;
        }
        self.wheel_remainder_milli_px %= row_distance;
        self.scroll_window(-steps, visible_lines, row_count)
    }

    fn scroll_window(&mut self, delta_lines: i64, visible_lines: usize, row_count: usize) -> bool {
        let total = row_count.saturating_add(1);
        let visible = visible_lines.max(1).min(total);
        let max_scroll = total.saturating_sub(visible);
        let next = (self.scroll as i64)
            .saturating_add(delta_lines)
            .clamp(0, max_scroll as i64) as usize;
        let selected = selected_inside_window(self.selected, next, visible, row_count);
        if next == self.scroll && selected == self.selected {
            return false;
        }
        self.scroll = next;
        self.selected = selected;
        true
    }

    #[must_use]
    pub fn ranked<'a>(&self, spaces: &'a [SpacePickerRow]) -> Vec<&'a SpacePickerRow> {
        let query = folded(&self.query);
        let mut ranked = Vec::new();
        for (order, space) in spaces.iter().enumerate() {
            let name = folded(&space.name);
            let Some(score) = match_score(&query, &name, &[]) else {
                continue;
            };
            ranked.push((score, order, space));
        }
        ranked.sort_by(
            |(left_score, left_order, _), (right_score, right_order, _)| {
                right_score
                    .cmp(left_score)
                    .then_with(|| left_order.cmp(right_order))
            },
        );
        ranked.into_iter().map(|(_, _, space)| space).collect()
    }

    /// Handle one key under the default keymap (tests).
    #[cfg(test)]
    #[must_use]
    pub fn key(
        &mut self,
        key: &Key,
        mods: ModifiersState,
        spaces: &[SpacePickerRow],
    ) -> SpacePickerVerdict {
        use crate::keybind::{default_overlay_action, Context};
        let overlay = default_overlay_action(Context::Picker, key, mods);
        let text = default_overlay_action(Context::Text, key, mods);
        self.key_resolved(key, mods, (overlay, text), spaces)
    }

    /// Act on the selected row as its activate key does (a click).
    #[must_use]
    pub fn activate_selected(&mut self, spaces: &[SpacePickerRow]) -> SpacePickerVerdict {
        self.key_resolved(
            &Key::Dead(None),
            ModifiersState::empty(),
            (Some("activate"), None),
            spaces,
        )
    }

    /// Handle one key. `overlay` and `text` are the picker and text-field
    /// contexts' actions for it; other keys type into the query.
    #[must_use]
    pub fn key_resolved(
        &mut self,
        key: &Key,
        mods: ModifiersState,
        (overlay, text): (Option<&str>, Option<&str>),
        spaces: &[SpacePickerRow],
    ) -> SpacePickerVerdict {
        if let Some(name) = self.confirm.clone() {
            return match overlay {
                Some("cancel") => {
                    self.confirm = None;
                    SpacePickerVerdict::Consumed
                }
                Some("activate" | "open_new_space") if self.kind == SpacePickerKind::Delete => {
                    self.confirm = None;
                    self.status = Some(format!("deleted {name}"));
                    SpacePickerVerdict::Deleted(name)
                }
                Some("activate" | "open_new_space") => {
                    self.confirm = None;
                    SpacePickerVerdict::Confirmed(name)
                }
                _ => SpacePickerVerdict::Consumed,
            };
        }
        match overlay {
            Some("cancel") => return SpacePickerVerdict::Close,
            Some(action @ ("activate" | "open_new_space")) => {
                let Some(row) = self.ranked(spaces).get(self.selected).copied() else {
                    return SpacePickerVerdict::Consumed;
                };
                return match self.kind {
                    SpacePickerKind::Attach if action == "open_new_space" => {
                        SpacePickerVerdict::OpenNewSpace(row.name.clone())
                    }
                    SpacePickerKind::Open | SpacePickerKind::Remote | SpacePickerKind::Attach => {
                        SpacePickerVerdict::Open(row.name.clone())
                    }
                    SpacePickerKind::MovePane | SpacePickerKind::MoveSession => {
                        SpacePickerVerdict::Move(row.name.clone())
                    }
                    SpacePickerKind::Delete => {
                        self.confirm = Some(row.name.clone());
                        SpacePickerVerdict::Consumed
                    }
                };
            }
            Some(step @ ("up" | "down")) => {
                let count = self.ranked(spaces).len();
                if count > 0 {
                    self.selected = if step == "up" {
                        (self.selected + count - 1) % count
                    } else {
                        (self.selected + 1) % count
                    };
                }
                return SpacePickerVerdict::Consumed;
            }
            _ => {}
        }
        // Everything else edits the query. Ctrl, Alt and Super never do.
        if mods.control_key() || mods.alt_key() || mods.super_key() {
            return SpacePickerVerdict::Consumed;
        }
        if text == Some("delete_back") {
            self.query.pop();
            self.selected = self
                .selected
                .min(self.ranked(spaces).len().saturating_sub(1));
            return SpacePickerVerdict::Consumed;
        }
        if let Key::Character(text) = key {
            for character in text.chars().filter(|character| !character.is_control()) {
                self.query.push(character);
            }
            self.selected = 0;
            self.scroll = 0;
        }
        SpacePickerVerdict::Consumed
    }
}

/// Keep the highlighted row's line inside `[scroll, scroll + visible)`.
/// Line 0 is the section header. Row `n` is line `n + 1`.
fn selected_inside_window(
    selected: usize,
    scroll: usize,
    visible: usize,
    row_count: usize,
) -> usize {
    if row_count == 0 {
        return 0;
    }
    let last = row_count - 1;
    let first_row = scroll.saturating_sub(1).min(last);
    let last_row = scroll.saturating_add(visible).saturating_sub(2).min(last);
    selected.clamp(first_row, last_row.max(first_row))
}

fn excluded(action: Action, graphite: bool) -> bool {
    matches!(
        action,
        Action::CommandPalette | Action::PaletteFilterNext | Action::PaletteFilterPrev
    ) || (!graphite && matches!(action, Action::Transparency | Action::ChromeLayout))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct MatchScore {
    class: u8,
    word_start_hits: usize,
}

/// Rank: exact name (4) > name prefix (3) > name contains the query (2) >
/// name subsequence (1) > description-only subsequence (0); word-start hits
/// break ties. A name hit always beats a description-only hit, so typing
/// `tab` lists `new_tab` before "focus the pane below".
fn match_score(query: &[char], name: &[char], describe: &[char]) -> Option<MatchScore> {
    if query.is_empty() {
        return Some(MatchScore {
            class: 0,
            word_start_hits: 0,
        });
    }
    if query == name {
        return Some(MatchScore {
            class: 4,
            word_start_hits: 0,
        });
    }
    if name.starts_with(query) {
        return Some(MatchScore {
            class: 3,
            word_start_hits: 0,
        });
    }
    if name.windows(query.len()).any(|window| window == query) {
        return Some(MatchScore {
            class: 2,
            word_start_hits: 0,
        });
    }
    if let Some(positions) = subsequence_positions(query, name) {
        return Some(MatchScore {
            class: 1,
            word_start_hits: word_start_hits(&positions, name),
        });
    }
    let positions = subsequence_positions(query, describe)?;
    Some(MatchScore {
        class: 0,
        word_start_hits: word_start_hits(&positions, describe),
    })
}

fn subsequence_positions(query: &[char], text: &[char]) -> Option<Vec<usize>> {
    let mut positions = Vec::with_capacity(query.len());
    let mut text_index = 0;
    for wanted in query {
        let found = text[text_index..]
            .iter()
            .position(|candidate| candidate == wanted)?;
        text_index += found + 1;
        positions.push(text_index - 1);
    }
    Some(positions)
}

fn word_start_hits(positions: &[usize], text: &[char]) -> usize {
    positions
        .iter()
        .filter(|&&position| position == 0 || !text[position - 1].is_alphanumeric())
        .count()
}

fn folded(text: &str) -> Vec<char> {
    text.chars()
        .flat_map(char::to_lowercase)
        .collect::<Vec<_>>()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remapped_palette_menu_and_picker_keys_act_and_the_old_keys_do_not() {
        use crate::keybind::{action_in, keymap_from_contexts, Context};
        let keymap = keymap_from_contexts(
            "[key_contexts.palette]\ndown = \"ctrl+j\"\ncancel = \"ctrl+alt+q\"\n\
             [key_contexts.menu]\ndown = \"j\"\n\
             [key_contexts.picker]\ncancel = \"ctrl+alt+q\"\n",
        );
        let none = ModifiersState::empty();
        let ctrl = ModifiersState::CONTROL;
        let ctrl_alt = ModifiersState::CONTROL | ModifiersState::ALT;
        let j = Key::Character("j".into());
        let q = Key::Character("q".into());
        let down = Key::Named(NamedKey::ArrowDown);
        let escape = Key::Named(NamedKey::Escape);

        let mut palette = Palette::default();
        let press = |palette: &mut Palette, key: &Key, mods| {
            let overlay = action_in(&keymap, Context::Palette, key, mods);
            let text = action_in(&keymap, Context::Text, key, mods);
            palette.key_resolved(key, mods, None, (overlay, text), &keymap)
        };
        assert_eq!(press(&mut palette, &j, ctrl), PaletteVerdict::Consumed);
        assert_eq!(palette.selected, 1, "Ctrl+J moves down");
        assert_eq!(press(&mut palette, &down, none), PaletteVerdict::Consumed);
        assert_eq!(palette.selected, 1, "Down no longer moves");
        assert_eq!(press(&mut palette, &escape, none), PaletteVerdict::Consumed);
        assert_eq!(press(&mut palette, &q, ctrl_alt), PaletteVerdict::Close);
        assert_eq!(press(&mut palette, &j, none), PaletteVerdict::Consumed);
        assert_eq!(palette.query, "j", "an unbound letter still types");

        let mut menu = ContextMenu::new(ContextMenuKind::Pane);
        let overlay = action_in(&keymap, Context::Menu, &j, none);
        assert_eq!(menu.key_resolved(overlay, 3), ContextMenuVerdict::Consumed);
        assert_eq!(menu.selected, 1, "J moves down the menu");
        let overlay = action_in(&keymap, Context::Menu, &down, none);
        assert_eq!(menu.key_resolved(overlay, 3), ContextMenuVerdict::Consumed);
        assert_eq!(menu.selected, 1, "Down no longer moves");

        let mut picker = SpacePicker::new(SpacePickerKind::Open);
        let overlay = action_in(&keymap, Context::Picker, &escape, none);
        assert_eq!(
            picker.key_resolved(&escape, none, (overlay, None), &[]),
            SpacePickerVerdict::Consumed
        );
        let overlay = action_in(&keymap, Context::Picker, &q, ctrl_alt);
        assert_eq!(
            picker.key_resolved(&q, ctrl_alt, (overlay, None), &[]),
            SpacePickerVerdict::Close
        );
    }

    #[test]
    fn every_context_menu_made_is_a_new_opening() {
        let first = ContextMenu::new(ContextMenuKind::Pane);
        let second = ContextMenu::new(ContextMenuKind::Pane);
        assert_ne!(first.opening, second.opening);
        assert_ne!(first.opening, 0, "0 is for dialogs that are not menus");
    }

    fn empty_mods() -> ModifiersState {
        ModifiersState::empty()
    }

    fn ctrl() -> ModifiersState {
        ModifiersState::CONTROL
    }

    fn keymap() -> KeyMap {
        KeyMap::default()
    }

    fn press(palette: &mut Palette, key: Key) -> PaletteVerdict {
        palette.key(&key, empty_mods(), None, &keymap())
    }

    fn names(rows: &[PaletteRow]) -> Vec<&str> {
        rows.iter().map(|row| row.name.as_str()).collect()
    }

    #[test]
    fn preset_actions_appear_and_filter() {
        let view = Palette::default().view(&keymap());
        let names = names(&view.matches);
        for name in [
            "Preset single",
            "Preset split horizontal",
            "Preset split vertical",
            "Preset grid",
        ] {
            assert!(names.contains(&name), "missing {name} in {names:?}");
        }
        let grid_index = view
            .matches
            .iter()
            .position(|row| row.entry == PaletteEntry::Action(Action::PresetGrid))
            .expect("preset_grid row");
        assert_eq!(view.matches[grid_index].chord_label, "");
        let detail = view.detail(grid_index).expect("preset_grid detail");
        assert_eq!(detail.chords, "unbound");
        assert_eq!(detail.config_key, "preset_grid");

        let filtered = Palette {
            query: "preset_grid".into(),
            ..Palette::default()
        };
        let view = filtered.view(&keymap());
        assert_eq!(
            view.matches.first().map(|row| row.entry),
            Some(PaletteEntry::Action(Action::PresetGrid))
        );
        assert!(view
            .matches
            .iter()
            .all(|row| row.name.to_ascii_lowercase().contains("preset")));
    }

    #[test]
    fn open_config_is_a_palette_only_settings_action() {
        let palette = Palette {
            query: "open_config".into(),
            ..Palette::default()
        };
        let view = palette.view(&keymap());
        let index = view
            .matches
            .iter()
            .position(|row| row.entry == PaletteEntry::Action(Action::OpenConfig))
            .expect("open_config row");
        let row = &view.matches[index];
        assert_eq!(row.entry.group(), ActionGroup::Settings);
        assert_eq!(row.name, "Open config");
        assert!(row.describe.starts_with("edit the config file — "));
        assert!(row
            .describe
            .contains(&config::config_path().display().to_string()));
        assert!(row.entry.detail_text().contains("edit the config file — "));
        assert_eq!(row.chord_label, "");
        let detail = view.detail(index).expect("open_config detail");
        assert_eq!(detail.chords, "unbound");
        assert_eq!(detail.config_key, "open_config");
    }

    fn shift() -> ModifiersState {
        ModifiersState::SHIFT
    }

    #[test]
    fn typed_character_key_keeps_shifted_glyphs_without_ctrl() {
        let minus = Key::Character("-".into());
        let underscore = Key::Character("_".into());
        let four = Key::Character("4".into());
        let dollar = Key::Character("$".into());
        let r_lower = Key::Character("r".into());
        let r_upper = Key::Character("R".into());
        assert_eq!(
            typed_character_key(&minus, &underscore, Some("_"), shift()),
            underscore
        );
        assert_eq!(
            typed_character_key(&four, &dollar, Some("$"), shift()),
            dollar
        );
        assert_eq!(
            typed_character_key(&r_lower, &r_upper, Some("R"), shift()),
            r_upper
        );
        let mut ctrl_shift = shift();
        ctrl_shift |= ModifiersState::CONTROL;
        assert_eq!(
            typed_character_key(&minus, &underscore, Some("_"), ctrl_shift),
            minus,
            "ctrl keeps the unshifted key for chord lookup"
        );
        assert_eq!(
            typed_character_key(
                &Key::Named(NamedKey::Escape),
                &Key::Named(NamedKey::Escape),
                None,
                shift()
            ),
            Key::Named(NamedKey::Escape)
        );
    }

    #[test]
    fn underscore_dollar_and_uppercase_reach_the_query_and_match_rename_pane() {
        let mut palette = Palette::default();
        for key in ["r", "e", "n", "a", "m", "e", "_", "p", "a", "n", "e"] {
            assert_eq!(
                press(&mut palette, Key::Character(key.into())),
                PaletteVerdict::Consumed
            );
        }
        assert_eq!(palette.query, "rename_pane");
        let view = palette.view(&keymap());
        assert_eq!(
            view.matches.first().map(|row| row.entry),
            Some(PaletteEntry::Action(Action::RenamePane))
        );
        assert!(names(&view.matches).contains(&"Rename pane"));

        let mut symbols = Palette::default();
        assert_eq!(
            press(&mut symbols, Key::Character("$".into())),
            PaletteVerdict::Consumed
        );
        assert_eq!(
            press(&mut symbols, Key::Character("R".into())),
            PaletteVerdict::Consumed
        );
        assert_eq!(symbols.query, "$R");
        let renamed = Palette {
            query: "rename_pane".into(),
            ..Palette::default()
        };
        assert_eq!(
            renamed.view(&keymap()).matches.first().map(|row| row.entry),
            Some(PaletteEntry::Action(Action::RenamePane))
        );
    }

    #[test]
    fn unmatched_query_returns_empty_list() {
        let palette = Palette {
            query: "zzzz".into(),
            ..Palette::default()
        };
        assert!(palette.view(&keymap()).is_empty());
    }

    #[test]
    fn empty_query_returns_documentation_order_with_families_collapsed() {
        let graphite = Palette {
            show_graphite: true,
            ..Palette::default()
        };
        let graphite_view = graphite.view(&keymap());
        let graphite_names = names(&graphite_view.matches);
        assert!(graphite_names.contains(&"Transparency"));
        let view = Palette::default().view(&keymap());
        let names = names(&view.matches);
        assert_eq!(names.first(), Some(&"Split right"));
        assert!(!names.contains(&"Command palette"));
        assert!(!names.contains(&"Palette filter next"));
        assert!(
            !names.contains(&"Transparency"),
            "classic palettes hide the graphite dialog"
        );
        assert_eq!(
            names.iter().filter(|n| n.starts_with("Select tab")).count(),
            1
        );
        assert_eq!(names.iter().filter(|n| n.starts_with("Layout ")).count(), 1);
        assert!(names.contains(&"Select tab 1…9"));
        assert!(names.contains(&"Layout 2…9"));
        assert!(names.contains(&"Preset grid"));
        let family = view
            .matches
            .iter()
            .find(|row| row.entry == PaletteEntry::SelectTabFamily)
            .unwrap();
        assert_eq!(family.chord_label, "C-S-1…9");
        let layout = view
            .matches
            .iter()
            .find(|row| row.entry == PaletteEntry::LayoutFamily)
            .unwrap();
        assert_eq!(layout.chord_label, "C-S-F2…9");
    }

    #[test]
    fn chord_column_joins_same_modifier_aliases_only() {
        let view = Palette::default().view(&keymap());
        let split = view
            .matches
            .iter()
            .find(|row| row.entry == PaletteEntry::Action(Action::SplitRight))
            .unwrap();
        assert_eq!(split.chord_label, "C-S-\\ · C-S-E");
    }

    #[test]
    fn family_enter_then_digit_runs_the_member() {
        let mut palette = Palette {
            query: "select_tab".into(),
            ..Palette::default()
        };
        let view = palette.view(&keymap());
        assert_eq!(
            view.matches.first().map(|row| row.entry),
            Some(PaletteEntry::SelectTabFamily)
        );
        assert_eq!(
            press(&mut palette, Key::Named(NamedKey::Enter)),
            PaletteVerdict::Consumed
        );
        assert_eq!(palette.awaiting_digit, Some(PaletteEntry::SelectTabFamily));
        assert_eq!(
            press(&mut palette, Key::Character("x".into())),
            PaletteVerdict::Consumed
        );
        assert_eq!(
            press(&mut palette, Key::Character("3".into())),
            PaletteVerdict::Run(Action::SelectTab(3))
        );
        assert_eq!(palette.awaiting_digit, None);

        let mut layout = Palette {
            query: "layout_2".into(),
            ..Palette::default()
        };
        let _ = press(&mut layout, Key::Named(NamedKey::Enter));
        assert_eq!(
            press(&mut layout, Key::Character("1".into())),
            PaletteVerdict::Consumed,
            "layout has no member 1"
        );
        assert_eq!(
            press(&mut layout, Key::Named(NamedKey::Escape)),
            PaletteVerdict::Consumed,
            "Esc cancels the digit wait, not the palette"
        );
        assert_eq!(layout.awaiting_digit, None);
        let _ = press(&mut layout, Key::Named(NamedKey::Enter));
        assert_eq!(
            press(&mut layout, Key::Character("4".into())),
            PaletteVerdict::Run(Action::Layout(4))
        );
    }

    #[test]
    fn chips_filter_by_group_and_cycle_both_ways() {
        let mut palette = Palette::default();
        assert_eq!(palette.chip_index(), 0);
        assert_eq!(
            palette.key(&Key::Named(NamedKey::ArrowRight), ctrl(), None, &keymap(),),
            PaletteVerdict::Consumed
        );
        assert_eq!(palette.filter, Some(ActionGroup::Panes));
        let view = palette.view(&keymap());
        assert!(view
            .matches
            .iter()
            .all(|row| row.entry.group() == ActionGroup::Panes));
        assert!(names(&view.matches).contains(&"Split right"));
        assert!(!names(&view.matches).contains(&"New tab"));

        let _ = palette.key(&Key::Named(NamedKey::ArrowLeft), ctrl(), None, &keymap());
        assert_eq!(palette.filter, None);
        let _ = palette.key(&Key::Named(NamedKey::ArrowLeft), ctrl(), None, &keymap());
        assert_eq!(palette.filter, Some(ActionGroup::Settings));
        assert_eq!(palette.chip_index(), Palette::chip_labels().len() - 1);

        // The bindable actions cycle too, whatever key carried them.
        let _ = palette.key(
            &Key::Character("j".into()),
            empty_mods(),
            Some(Action::PaletteFilterNext),
            &keymap(),
        );
        assert_eq!(palette.filter, None);
        assert_eq!(palette.query, "", "a bound chip key does not type");
    }

    #[test]
    fn layout_tab_features_chrome_layout_at_top_and_settings_tab_features_full_settings() {
        assert!(Palette::chip_labels().contains(&"Settings"));
        let layout_palette = Palette {
            filter: Some(ActionGroup::Layout),
            show_graphite: true,
            ..Palette::default()
        };
        let layout_view = layout_palette.view(&keymap());
        assert_eq!(
            layout_view.matches.first().map(|row| row.entry),
            Some(PaletteEntry::Action(Action::ChromeLayout)),
            "chrome_layout must be the top featured row in Layout"
        );
        assert!(
            layout_view.matches[0]
                .describe
                .contains("layout: bars | sidebar"),
            "{}",
            layout_view.matches[0].describe
        );

        let settings_palette = Palette {
            filter: Some(ActionGroup::Settings),
            show_graphite: true,
            ..Palette::default()
        };
        let settings_view = settings_palette.view(&keymap());
        assert_eq!(
            settings_view.matches.first().map(|row| row.entry),
            Some(PaletteEntry::Action(Action::FullSettings)),
            "full_settings must be the top row in the Settings tab"
        );
        assert!(settings_view
            .matches
            .iter()
            .all(|row| row.entry.group() == ActionGroup::Settings));
    }

    #[test]
    fn query_and_chip_combine() {
        let palette = Palette {
            query: "sp".into(),
            filter: Some(ActionGroup::Spaces),
            ..Palette::default()
        };
        let view = palette.view(&keymap());
        assert_eq!(
            names(&view.matches),
            vec![
                "Space rail focus",
                "Space rail context menu",
                "Space settings",
                "Space rail next",
                "Space rail previous",
                "Open space",
                "Delete space",
                "Move pane to space",
                "Undo space change",
                "Save space",
                "Stop server",
                "Start server",
                "Attach session",
                "Activity Monitor",
                "Jump to needs you",
                "Terminal switcher"
            ]
        );
        let panes = Palette {
            query: "sp".into(),
            filter: Some(ActionGroup::Panes),
            ..Palette::default()
        };
        let view = panes.view(&keymap());
        assert_eq!(
            names(&view.matches).first(),
            Some(&"Split right"),
            "{:?}",
            names(&view.matches)
        );
        assert!(!names(&view.matches).contains(&"Open space"));
    }

    #[test]
    fn recents_lead_the_selection_and_follow_query_and_chip() {
        let mut recent = Vec::new();
        assert!(push_recent(&mut recent, Action::Find));
        assert!(push_recent(&mut recent, Action::SplitRight));
        assert!(push_recent(&mut recent, Action::RenameTab));
        assert!(
            push_recent(&mut recent, Action::SplitRight),
            "moves to the front"
        );
        assert!(
            !push_recent(&mut recent, Action::SplitRight),
            "already first"
        );
        assert!(!push_recent(&mut recent, Action::CommandPalette));
        assert_eq!(
            recent,
            vec![Action::SplitRight, Action::RenameTab, Action::Find]
        );
        for n in 1..=4 {
            assert!(push_recent(&mut recent, Action::SelectTab(n)));
        }
        assert_eq!(recent.len(), RECENT_CAP);
        assert_eq!(recent[0], Action::SelectTab(4));
        assert!(!recent.contains(&Action::Find), "oldest falls off");

        let mut palette = Palette::with_recent(recent.clone());
        let view = palette.view(&keymap());
        assert_eq!(view.recent.len(), RECENT_CAP);
        assert_eq!(view.recent[0].name, "Select tab 4");
        assert_eq!(
            view.row(0).map(|row| row.entry),
            Some(PaletteEntry::Action(Action::SelectTab(4)))
        );
        assert_eq!(
            press(&mut palette, Key::Named(NamedKey::Enter)),
            PaletteVerdict::Run(Action::SelectTab(4))
        );

        palette.query = "split".into();
        let view = palette.view(&keymap());
        assert_eq!(names(&view.recent), vec!["Split right"]);
        assert_eq!(names(&view.matches).first(), Some(&"Split right"));

        palette.query.clear();
        palette.filter = Some(ActionGroup::Tabs);
        let view = palette.view(&keymap());
        assert_eq!(
            names(&view.recent),
            vec![
                "Select tab 4",
                "Select tab 3",
                "Select tab 2",
                "Select tab 1"
            ],
            "split_right is Panes; rename_tab fell off the cap"
        );
    }

    #[test]
    fn recents_persist_round_trip_and_ignore_junk() {
        let dir = std::env::temp_dir().join(format!("pt92-recent-{}", std::process::id()));
        let path = dir.join(RECENT_FILE);
        assert!(load_recent(&path).is_empty(), "missing file is empty");
        let recent = vec![Action::ZoomPane, Action::Layout(4), Action::Find];
        save_recent(&path, &recent).unwrap();
        assert_eq!(load_recent(&path), recent);
        std::fs::write(
            &path,
            r#"["find","nope","command_palette","find","split_down","a","b","c","d","e"]"#,
        )
        .unwrap();
        let loaded = load_recent(&path);
        assert_eq!(loaded, vec![Action::Find, Action::SplitDown]);
        std::fs::write(&path, "not json").unwrap();
        assert!(load_recent(&path).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detail_box_names_the_config_key_and_note() {
        let palette = Palette {
            query: "split_right".into(),
            ..Palette::default()
        };
        let view = palette.view(&keymap());
        let detail = view.detail(0).unwrap();
        assert_eq!(detail.name, "Split right");
        assert_eq!(
            detail.text,
            "split the focused pane to the right. New pane inherits the cwd."
        );
        assert_eq!(detail.chords, "C-S-\\ · C-S-E");
        assert_eq!(detail.config_key, "split_right");
        let family = Palette {
            query: "layout".into(),
            ..Palette::default()
        };
        let view = family.view(&keymap());
        let detail = view.detail(0).unwrap();
        assert_eq!(detail.config_key, "layout_N");
        assert!(detail.text.contains("Spawns panes up to N"));
    }

    #[test]
    fn human_titles_keep_snake_case_search_and_omit_unbound_row_noise() {
        let palette = Palette {
            show_graphite: true,
            ..Palette::default()
        };
        let view = palette.view(&keymap());
        assert!(!view.matches.is_empty());
        for (index, row) in view.matches.iter().enumerate() {
            assert!(
                !row.name.contains('_'),
                "palette row {:?} must use a human-readable label",
                row.name
            );
            assert!(
                row.name.chars().next().is_some_and(char::is_uppercase),
                "palette row {:?} must be Sentence-case",
                row.name
            );
            assert_ne!(
                row.chord_label, "unbound",
                "unbound rows must leave the right shortcut column blank"
            );
            let detail = view.detail(index).expect("detail box for row");
            assert_eq!(detail.config_key, row.entry.config_key());
            if row.chord_label.is_empty() {
                assert_eq!(detail.chords, "unbound");
            } else {
                assert_eq!(detail.chords, row.chord_label);
            }
        }

        // Searching by raw snake_case key or human title both find the command.
        for query in [
            "chrome_layout",
            "Chrome layout",
            "plugins_check",
            "Check plug-ins",
            "select_tab_N",
            "layout_N",
        ] {
            let searched = Palette {
                query: query.into(),
                show_graphite: true,
                ..Palette::default()
            };
            let matches = searched.view(&keymap()).matches;
            assert!(
                !matches.is_empty(),
                "expected query {query:?} to match a command"
            );
        }
    }

    #[test]
    fn split_ranking_prefers_name_prefix_and_keeps_ties_in_order() {
        let palette = Palette {
            query: "split".into(),
            ..Palette::default()
        };
        let view = palette.view(&keymap());
        assert_eq!(names(&view.matches)[..2], ["Split right", "Split down"]);
    }

    #[test]
    fn subsequence_query_matches_spr() {
        let palette = Palette {
            query: "spr".into(),
            ..Palette::default()
        };
        let view = palette.view(&keymap());
        assert_eq!(names(&view.matches).first(), Some(&"Split right"));
    }

    #[test]
    fn name_hits_outrank_description_hits() {
        let palette = Palette {
            query: "tab".into(),
            ..Palette::default()
        };
        let view = palette.view(&keymap());
        let top: Vec<&str> = names(&view.matches).into_iter().take(5).collect();
        assert!(
            top.iter()
                .all(|name| name.to_ascii_lowercase().contains("tab")),
            "name matches lead: {top:?}"
        );
        assert!(
            names(&view.matches).contains(&"Focus down"),
            "description hits still list"
        );
    }

    #[test]
    fn up_and_down_wrap_across_recent_and_matches() {
        let mut palette = Palette {
            query: "focus".into(),
            ..Palette::with_recent(vec![Action::FocusLeft])
        };
        let count = palette.view(&keymap()).len();
        assert!(count > 2);
        let _ = press(&mut palette, Key::Named(NamedKey::ArrowUp));
        assert_eq!(palette.selected, count - 1);
        let _ = press(&mut palette, Key::Named(NamedKey::ArrowDown));
        assert_eq!(palette.selected, 0);
        let _ = press(&mut palette, Key::Named(NamedKey::End));
        assert_eq!(palette.selected, count - 1);
        let _ = press(&mut palette, Key::Named(NamedKey::Home));
        assert_eq!(palette.selected, 0);
    }

    #[test]
    fn enter_runs_selected_action_and_escape_closes() {
        let mut palette = Palette {
            query: "split_right".into(),
            ..Palette::default()
        };
        assert_eq!(
            press(&mut palette, Key::Named(NamedKey::Enter)),
            PaletteVerdict::Run(Action::SplitRight)
        );
        let mut palette = Palette::default();
        assert_eq!(
            press(&mut palette, Key::Named(NamedKey::Escape)),
            PaletteVerdict::Close
        );
        assert_eq!(
            press(&mut palette, Key::Named(NamedKey::Tab)),
            PaletteVerdict::Consumed
        );
    }

    fn sample_spaces() -> Vec<SpacePickerRow> {
        vec![
            SpacePickerRow {
                name: "alpha".into(),
                sessions: 2,
                saved_at_unix: 10,
            },
            SpacePickerRow {
                name: "beta".into(),
                sessions: 1,
                saved_at_unix: 20,
            },
        ]
    }

    #[test]
    fn space_picker_filters_and_deletes_on_confirm() {
        let spaces = sample_spaces();
        let mut picker = SpacePicker::new(SpacePickerKind::Delete);
        assert_eq!(picker.ranked(&spaces).len(), 2);
        let _ = picker.key(&Key::Character("b".into()), empty_mods(), &spaces);
        let ranked = picker.ranked(&spaces);
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].name, "beta");
        assert_eq!(
            picker.key(&Key::Named(NamedKey::Enter), empty_mods(), &spaces),
            SpacePickerVerdict::Consumed
        );
        assert_eq!(picker.confirm.as_deref(), Some("beta"));
        assert_eq!(
            picker.key(&Key::Named(NamedKey::Enter), empty_mods(), &spaces),
            SpacePickerVerdict::Deleted("beta".into())
        );
        assert_eq!(picker.status.as_deref(), Some("deleted beta"));
    }

    #[test]
    fn space_picker_navigation_and_cancel_never_delete_or_move_accidentally() {
        let spaces = sample_spaces();
        let mut picker = SpacePicker::new(SpacePickerKind::Delete);
        let press =
            |picker: &mut SpacePicker, key| picker.key(&Key::Named(key), empty_mods(), &spaces);
        press(&mut picker, NamedKey::ArrowUp);
        assert_eq!(picker.selected, 1);
        press(&mut picker, NamedKey::ArrowDown);
        assert_eq!(picker.selected, 0);
        press(&mut picker, NamedKey::Enter);
        assert_eq!(picker.confirm.as_deref(), Some("alpha"));
        assert_eq!(
            press(&mut picker, NamedKey::ArrowDown),
            SpacePickerVerdict::Consumed
        );
        assert_eq!(picker.confirm.as_deref(), Some("alpha"));
        press(&mut picker, NamedKey::Escape);
        assert!(picker.confirm.is_none());
        assert!(picker.status.is_none());
        let _ = picker.key(&Key::Character("missing\n".into()), empty_mods(), &spaces);
        assert_eq!(picker.query, "missing");
        assert_eq!(
            press(&mut picker, NamedKey::Enter),
            SpacePickerVerdict::Consumed
        );
        assert_eq!(
            press(&mut picker, NamedKey::ArrowDown),
            SpacePickerVerdict::Consumed
        );
        press(&mut picker, NamedKey::Backspace);
        assert_eq!(picker.query, "missin");
        assert_eq!(picker.selected, 0);
        assert_eq!(
            picker.key(
                &Key::Named(NamedKey::Enter),
                ModifiersState::CONTROL,
                &spaces
            ),
            SpacePickerVerdict::Consumed
        );
        assert_eq!(
            press(&mut picker, NamedKey::Escape),
            SpacePickerVerdict::Close
        );
        let mut mover = SpacePicker::new(SpacePickerKind::MoveSession);
        assert_eq!(
            press(&mut mover, NamedKey::Enter),
            SpacePickerVerdict::Move("alpha".into())
        );
    }

    fn every_modifier_state() -> Vec<ModifiersState> {
        vec![
            ModifiersState::empty(),
            ModifiersState::SHIFT,
            ModifiersState::CONTROL,
            ModifiersState::ALT,
            ModifiersState::SUPER,
            ModifiersState::CONTROL | ModifiersState::SHIFT,
            ModifiersState::ALT | ModifiersState::SUPER,
        ]
    }

    fn escape_spellings() -> Vec<Key> {
        vec![
            Key::Named(NamedKey::Escape),
            Key::Character("\u{1b}".into()),
        ]
    }

    #[test]
    fn escape_closes_the_palette_under_any_held_modifier_or_spelling() {
        let keymap = KeyMap::default();
        for mods in every_modifier_state() {
            for key in escape_spellings() {
                let mut palette = Palette::default();
                assert_eq!(
                    palette.key(&key, mods, None, &keymap),
                    PaletteVerdict::Close,
                    "{key:?} with {mods:?}"
                );
            }
        }
    }

    #[test]
    fn escape_backs_out_of_a_digit_prompt_before_it_closes_the_palette() {
        let keymap = KeyMap::default();
        for mods in every_modifier_state() {
            let mut palette = Palette {
                awaiting_digit: Some(PaletteEntry::SelectTabFamily),
                ..Palette::default()
            };
            let escape = Key::Named(NamedKey::Escape);
            assert_eq!(
                palette.key(&escape, mods, None, &keymap),
                PaletteVerdict::Consumed,
                "{mods:?}"
            );
            assert!(palette.awaiting_digit.is_none(), "{mods:?}");
            assert_eq!(
                palette.key(&escape, mods, None, &keymap),
                PaletteVerdict::Close,
                "{mods:?}"
            );
        }
    }

    #[test]
    fn other_keys_under_a_held_command_modifier_still_do_not_close_the_palette() {
        let keymap = KeyMap::default();
        let mut palette = Palette::default();
        for key in [Key::Named(NamedKey::Enter), Key::Character("q".into())] {
            assert_eq!(
                palette.key(&key, ModifiersState::ALT, None, &keymap),
                PaletteVerdict::Consumed
            );
        }
    }

    #[test]
    fn escape_closes_the_space_picker_under_any_held_modifier_or_spelling() {
        let spaces = sample_spaces();
        for mods in every_modifier_state() {
            for key in escape_spellings() {
                let mut picker = SpacePicker::new(SpacePickerKind::Open);
                assert_eq!(
                    picker.key(&key, mods, &spaces),
                    SpacePickerVerdict::Close,
                    "{key:?} with {mods:?}"
                );
            }
        }
    }

    #[test]
    fn escape_cancels_a_pending_delete_confirmation_under_a_held_modifier() {
        let spaces = sample_spaces();
        for mods in every_modifier_state() {
            let mut picker = SpacePicker::new(SpacePickerKind::Delete);
            let _ = picker.key(&Key::Named(NamedKey::Enter), empty_mods(), &spaces);
            assert!(picker.confirm.is_some());
            assert_eq!(
                picker.key(&Key::Named(NamedKey::Escape), mods, &spaces),
                SpacePickerVerdict::Consumed
            );
            assert!(picker.confirm.is_none(), "{mods:?}");
        }
    }

    #[test]
    fn space_picker_open_enter_returns_name() {
        let spaces = sample_spaces();
        let mut picker = SpacePicker::new(SpacePickerKind::Open);
        assert_eq!(
            picker.key(&Key::Named(NamedKey::Enter), empty_mods(), &spaces),
            SpacePickerVerdict::Open("alpha".into())
        );
    }

    #[test]
    fn remote_space_picker_enter_returns_the_row_name() {
        let spaces = sample_spaces();
        let mut picker = SpacePicker::new(SpacePickerKind::Remote);
        assert_eq!(
            picker.key(&Key::Named(NamedKey::Enter), empty_mods(), &spaces),
            SpacePickerVerdict::Open("alpha".into())
        );
        assert_eq!(
            picker.key(&Key::Named(NamedKey::Escape), empty_mods(), &spaces),
            SpacePickerVerdict::Close
        );
    }

    #[test]
    fn attach_picker_shift_enter_asks_for_a_new_space_and_confirm_returns_confirmed() {
        let spaces = sample_spaces();
        let mut picker = SpacePicker::new(SpacePickerKind::Attach);
        assert_eq!(
            picker.key(&Key::Named(NamedKey::Enter), empty_mods(), &spaces),
            SpacePickerVerdict::Open("alpha".into())
        );
        assert_eq!(
            picker.key(&Key::Named(NamedKey::Enter), ModifiersState::SHIFT, &spaces),
            SpacePickerVerdict::OpenNewSpace("alpha".into())
        );
        // The host sets `confirm` before a move. Enter then confirms it and
        // never deletes; Escape drops the question and keeps the picker.
        picker.confirm = Some("alpha".into());
        assert_eq!(
            picker.key(&Key::Named(NamedKey::Escape), empty_mods(), &spaces),
            SpacePickerVerdict::Consumed
        );
        assert_eq!(picker.confirm, None);
        picker.confirm = Some("alpha".into());
        assert_eq!(
            picker.key(&Key::Named(NamedKey::Enter), empty_mods(), &spaces),
            SpacePickerVerdict::Confirmed("alpha".into())
        );
        assert_eq!(picker.confirm, None);
        assert_eq!(picker.status, None);
        // Shift+Enter means nothing new to other pickers.
        let mut open = SpacePicker::new(SpacePickerKind::Open);
        assert_eq!(
            open.key(&Key::Named(NamedKey::Enter), ModifiersState::SHIFT, &spaces),
            SpacePickerVerdict::Open("alpha".into())
        );
    }

    #[test]
    fn space_picker_move_enter_returns_name() {
        let spaces = sample_spaces();
        let mut picker = SpacePicker::new(SpacePickerKind::MovePane);
        assert_eq!(
            picker.key(&Key::Named(NamedKey::Enter), empty_mods(), &spaces),
            SpacePickerVerdict::Move("alpha".into())
        );
    }

    #[test]
    fn space_picker_click_opens_the_row_and_outside_click_closes() {
        let spaces = sample_spaces();
        let mut picker = SpacePicker::new(SpacePickerKind::Open);
        assert!(picker.query_focused);
        picker.query_focused = false;
        assert_eq!(
            picker.pointer(SpaceMenuTarget::Query, &spaces),
            SpacePickerVerdict::Consumed
        );
        assert!(picker.query_focused, "clicking search focuses the field");
        assert_eq!(
            picker.pointer(SpaceMenuTarget::Inside, &spaces),
            SpacePickerVerdict::Consumed
        );
        assert_eq!(
            picker.pointer(SpaceMenuTarget::Row(1), &spaces),
            SpacePickerVerdict::Open("beta".into())
        );

        let mut picker = SpacePicker::new(SpacePickerKind::Open);
        assert_eq!(
            picker.pointer(SpaceMenuTarget::Outside, &spaces),
            SpacePickerVerdict::Close
        );
        assert_eq!(
            picker.pointer(SpaceMenuTarget::Row(9), &spaces),
            SpacePickerVerdict::Consumed,
            "a row past the list does not open a space"
        );
    }

    #[test]
    fn space_picker_hover_moves_the_keyboard_highlight() {
        let mut picker = SpacePicker::new(SpacePickerKind::Open);
        picker.scroll = 4;
        assert!(picker.hover_row(2));
        assert_eq!(picker.selected, 2);
        assert_eq!(picker.scroll, 4, "hover must not jump the scroll window");
        assert!(!picker.hover_row(2));
    }

    #[test]
    fn space_picker_wheel_scrolls_inside_the_window_and_does_not_wrap() {
        let spaces: Vec<SpacePickerRow> = (0..30)
            .map(|index| SpacePickerRow {
                name: format!("space-{index}"),
                sessions: 1,
                saved_at_unix: index as u64,
            })
            .collect();
        let mut picker = SpacePicker::new(SpacePickerKind::Open);
        let visible = 8;
        assert!(
            !picker.scroll_by_wheel(4_000, 20, visible, spaces.len()),
            "a partial row does not scroll"
        );
        assert_eq!(picker.scroll, 0);
        assert!(
            !picker.scroll_by_wheel(20_000, 20, visible, spaces.len()),
            "wheel up at the top stays on the first row"
        );
        assert!(picker.scroll_by_wheel(-24_000, 20, visible, spaces.len()));
        assert_eq!(picker.scroll, 1);
        assert!(picker.scroll_by_wheel(-1_000_000_000, 20, visible, spaces.len()));
        let max_scroll = (spaces.len() + 1).saturating_sub(visible);
        assert_eq!(picker.scroll, max_scroll);
        assert!(!picker.scroll_by_wheel(-20_000, 20, visible, spaces.len()));
        assert_eq!(picker.scroll, max_scroll, "the list does not wrap");
        let selected_line = picker.selected + 1;
        assert!(selected_line >= picker.scroll);
        assert!(selected_line < picker.scroll + visible);
    }

    #[test]
    fn space_picker_delete_click_confirms_only_the_armed_row() {
        let spaces = sample_spaces();
        let mut picker = SpacePicker::new(SpacePickerKind::Delete);
        assert_eq!(
            picker.pointer(SpaceMenuTarget::Row(1), &spaces),
            SpacePickerVerdict::Consumed
        );
        assert_eq!(picker.confirm.as_deref(), Some("beta"));
        assert_eq!(
            picker.pointer(SpaceMenuTarget::Row(0), &spaces),
            SpacePickerVerdict::Consumed
        );
        assert_eq!(picker.confirm.as_deref(), Some("alpha"));
        assert_eq!(
            picker.pointer(SpaceMenuTarget::Row(0), &spaces),
            SpacePickerVerdict::Deleted("alpha".into())
        );
    }

    #[test]
    fn context_menus_wrap_consume_modifiers_and_confirm_for_both_targets() {
        for kind in [
            ContextMenuKind::SpaceChip,
            ContextMenuKind::Pane,
            ContextMenuKind::RailSpace,
            ContextMenuKind::RailSession,
            ContextMenuKind::RailSessionSolo,
            ContextMenuKind::RailPane,
        ] {
            let mut menu = ContextMenu::new(kind);
            assert_eq!(
                menu.key(&Key::Named(NamedKey::ArrowUp), empty_mods(), 3),
                ContextMenuVerdict::Consumed
            );
            assert_eq!(menu.selected, 2);
            assert_eq!(
                menu.key(&Key::Named(NamedKey::ArrowDown), empty_mods(), 3),
                ContextMenuVerdict::Consumed
            );
            assert_eq!(menu.selected, 0);
            assert_eq!(
                menu.key(&Key::Named(NamedKey::Enter), ModifiersState::CONTROL, 3),
                ContextMenuVerdict::Consumed
            );
            assert_eq!(
                menu.key(&Key::Named(NamedKey::Enter), empty_mods(), 3),
                ContextMenuVerdict::Activate(0)
            );
            menu.confirm = Some(0);
            assert_eq!(
                menu.key(&Key::Named(NamedKey::Enter), empty_mods(), 3),
                ContextMenuVerdict::Confirm(0)
            );
            assert_eq!(menu.confirm, Some(0));
            assert_eq!(
                menu.key(&Key::Named(NamedKey::Escape), empty_mods(), 3),
                ContextMenuVerdict::Close
            );
            assert_eq!(
                menu.key(&Key::Named(NamedKey::ArrowDown), empty_mods(), 0),
                ContextMenuVerdict::Consumed
            );
        }
    }

    #[test]
    fn escape_closes_every_context_menu_whatever_modifier_is_held() {
        let held = [
            ModifiersState::empty(),
            ModifiersState::SHIFT,
            ModifiersState::CONTROL,
            ModifiersState::ALT,
            ModifiersState::SUPER,
            ModifiersState::CONTROL | ModifiersState::SUPER,
        ];
        let escapes = [
            Key::Named(NamedKey::Escape),
            Key::Character("\u{1b}".into()),
        ];
        for kind in [
            ContextMenuKind::SpaceChip,
            ContextMenuKind::Pane,
            ContextMenuKind::RailSpace,
            ContextMenuKind::RailSession,
            ContextMenuKind::RailSessionSolo,
            ContextMenuKind::RailPane,
        ] {
            for mods in held {
                for escape in &escapes {
                    for rows in [0, 3] {
                        let mut menu = ContextMenu::new(kind);
                        assert_eq!(
                            menu.key(escape, mods, rows),
                            ContextMenuVerdict::Close,
                            "{kind:?} {mods:?} {escape:?} rows={rows}"
                        );
                    }
                }
            }
        }
        // Only Escape is exempt: another key under a held modifier is still
        // swallowed without acting.
        let mut menu = ContextMenu::new(ContextMenuKind::Pane);
        assert_eq!(
            menu.key(&Key::Character("x".into()), ModifiersState::CONTROL, 3),
            ContextMenuVerdict::Consumed
        );
    }

    #[test]
    fn only_escape_counts_as_escape() {
        assert!(is_escape(&Key::Named(NamedKey::Escape)));
        assert!(is_escape(&Key::Character("\u{1b}".into())));
        for other in [
            Key::Named(NamedKey::Enter),
            Key::Named(NamedKey::Tab),
            Key::Character("e".into()),
            Key::Character("".into()),
        ] {
            assert!(!is_escape(&other), "{other:?}");
        }
    }

    #[test]
    fn palette_footer_omits_conflicting_filter_hint() {
        let palette = Palette::default();
        assert!(!palette.footer().contains("filter"));
        assert!(!palette.footer().contains("C-←/→"));
        let waiting = Palette {
            awaiting_digit: Some(PaletteEntry::SelectTabFamily),
            ..Palette::default()
        };
        assert!(waiting.footer().contains("1–9"));
    }
}
