//! Terminal core for a browser page.
//!
//! The page receives a PTY byte stream from elsewhere, feeds it here, and
//! draws the rows this core reports as changed. Everything that touches the
//! DOM stays in the page; this crate only turns bytes into rows of styled
//! runs, so it is the same emulator as the native app and tests run natively.
//! The `wasm_bindgen` surface is in [`wasm`] (wasm32 only).

use prismattyc_core::{xterm_extended_rgb, CellRange, Color, Style, UnderlineStyle};
use prismattyc_emulator::{ColorQueryPalette, CursorShape, Emulator, EmulatorStateV1};
use prismattyc_keys::{encode, Mods};

#[cfg(target_arch = "wasm32")]
mod wasm;

/// u32 fields per run in [`PageTerminal::row_runs`].
pub const RUN_STRIDE: usize = 8;

/// The largest snapshot [`PageTerminal::restore`] accepts, in bytes.
///
/// A pane stream sends the pane's exported state in pieces; the page joins
/// them and hands the whole snapshot over at once. The emulator caps a pane's
/// scrollback at 96 MiB of cells, and a full budget of densely styled rows
/// exports as about 80 MiB of JSON, so 128 MiB leaves room without letting a
/// peer make the page allocate without bound. Larger snapshots are refused
/// before they are copied or parsed.
pub const MAX_SNAPSHOT_BYTES: usize = 128 * 1024 * 1024;

/// Run flag bits.
pub const FLAG_BOLD: u32 = 1;
pub const FLAG_ITALIC: u32 = 1 << 1;
/// The run is one double-width glyph covering two columns.
pub const FLAG_WIDE: u32 = 1 << 2;
/// The cell is inside the selection.
pub const FLAG_SELECTED: u32 = 1 << 6;
/// Underline style in bits 3..=5: 0 none, 1 single, 2 double, 3 curly, 4 dotted, 5 dashed.
pub const UNDERLINE_SHIFT: u32 = 3;

/// Refuse a snapshot over [`MAX_SNAPSHOT_BYTES`].
pub fn check_snapshot_size(len: usize) -> Result<(), String> {
    if len > MAX_SNAPSHOT_BYTES {
        return Err(format!(
            "snapshot: {len} bytes is over the {MAX_SNAPSHOT_BYTES}-byte limit"
        ));
    }
    Ok(())
}

/// Colors as 0xRRGGBBAA: default foreground, default background, then the 16 ANSI colors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Palette {
    pub foreground: u32,
    pub background: u32,
    pub ansi: [u32; 16],
}

impl Default for Palette {
    fn default() -> Self {
        Self {
            foreground: 0xd8dde6ff,
            background: 0x121214ff,
            ansi: [
                0x1d1f21ff, 0xcc6666ff, 0xb5bd68ff, 0xf0c674ff, 0x81a2beff, 0xb294bbff, 0x8abeb7ff,
                0xc5c8c6ff, 0x666666ff, 0xd54e53ff, 0xb9ca4aff, 0xe7c547ff, 0x7aa6daff, 0xc397d8ff,
                0x70c0b1ff, 0xeaeaeaff,
            ],
        }
    }
}

impl Palette {
    /// From `[foreground, background, ansi0..ansi15]`; `None` unless exactly 18 entries.
    pub fn from_slice(values: &[u32]) -> Option<Self> {
        let (&[foreground, background], ansi) = values.split_first_chunk::<2>()?;
        Some(Self {
            foreground,
            background,
            ansi: ansi.try_into().ok()?,
        })
    }

    fn resolve(&self, color: Color, default: u32) -> u32 {
        match color {
            Color::Default => default,
            Color::Ansi(n) => self.ansi[usize::from(n & 15)],
            Color::Indexed(n) => self.indexed(n),
            Color::Rgb { r, g, b } => rgba(r, g, b),
        }
    }

    fn indexed(&self, n: u8) -> u32 {
        xterm_extended_rgb(n).map_or_else(|| self.ansi[usize::from(n)], |[r, g, b]| rgba(r, g, b))
    }

    fn query_colors(&self) -> ColorQueryPalette {
        let rgb = |color: u32| {
            let [r, g, b, _] = color.to_be_bytes();
            [r, g, b]
        };
        ColorQueryPalette {
            ansi: self.ansi.map(rgb),
            foreground: rgb(self.foreground),
            background: rgb(self.background),
            cursor: rgb(self.foreground),
        }
    }

    /// Foreground, background and underline colors of a style, inverse applied.
    fn colors(&self, style: &Style) -> (u32, u32, u32) {
        let mut fg = self.resolve(style.foreground, self.foreground);
        let mut bg = self.resolve(style.background, self.background);
        if style.inverse {
            std::mem::swap(&mut fg, &mut bg);
        }
        let underline = self.resolve(style.underline_color, fg);
        (fg, bg, underline)
    }
}

const fn rgba(r: u8, g: u8, b: u8) -> u32 {
    ((r as u32) << 24) | ((g as u32) << 16) | ((b as u32) << 8) | 0xff
}

fn flags(style: &Style, wide: bool) -> u32 {
    let underline = match style.underline_style {
        UnderlineStyle::None => 0,
        UnderlineStyle::Single => 1,
        UnderlineStyle::Double => 2,
        UnderlineStyle::Curly => 3,
        UnderlineStyle::Dotted => 4,
        UnderlineStyle::Dashed => 5,
    };
    u32::from(style.bold)
        | (u32::from(style.italic) << 1)
        | (u32::from(wide) << 2)
        | (underline << UNDERLINE_SHIFT)
}

/// Cursor position and look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CursorState {
    pub row: usize,
    pub column: usize,
    pub visible: bool,
    /// 0 block, 1 underline, 2 bar.
    pub shape: u8,
    pub blink: bool,
}

/// Modes the page needs to encode keys and pastes for the program.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputModes {
    pub kitty_flags: u16,
    pub modify_other_keys: u8,
    pub cursor_keys_app: bool,
    pub bracketed_paste: bool,
}

/// Grow wasm memory once, up front, by what a full history will need.
///
/// History lines keep full-width rows, so 10000 lines at 152 columns take
/// about 55 MB. Growing linear memory while output streams in costs a frame
/// 5-30 ms, more as memory gets bigger. Allocating and freeing the whole
/// amount here moves that cost to startup; the allocator then reuses it.
#[cfg(target_arch = "wasm32")]
fn reserve_history_memory(columns: usize, rows: usize, scrollback: usize) {
    let cells = scrollback.saturating_add(rows).saturating_mul(columns);
    let bytes = cells.saturating_mul(std::mem::size_of::<prismattyc_core::Cell>());
    // black_box keeps the optimizer from removing an allocation nobody reads.
    drop(std::hint::black_box(Vec::<u8>::with_capacity(bytes)));
}

/// The emulator plus a palette, reporting changed rows as styled runs.
pub struct PageTerminal {
    emulator: Emulator,
    palette: Palette,
    /// Lines scrolled up from the live bottom; 0 is the live grid.
    view_offset: usize,
    /// Selection in absolute history rows (scrollback then the grid).
    selection: Option<CellRange>,
    /// The primary screen's view and selection, set aside while the
    /// alternate screen is up and restored when it closes.
    saved_primary: Option<PrimaryView>,
    /// Every visible row must be redrawn (view moved, selection changed).
    all_dirty: bool,
}

#[derive(Clone, Copy)]
struct PrimaryView {
    offset: usize,
    selection: Option<CellRange>,
}

impl PageTerminal {
    pub fn new(columns: usize, rows: usize, scrollback: usize) -> Self {
        #[cfg(target_arch = "wasm32")]
        reserve_history_memory(columns.max(1), rows.max(1), scrollback);
        let palette = Palette::default();
        let mut emulator = Emulator::new(columns.max(1), rows.max(1), scrollback);
        emulator.set_color_query_palette(palette.query_colors());
        Self {
            emulator,
            palette,
            view_offset: 0,
            selection: None,
            saved_primary: None,
            all_dirty: false,
        }
    }

    /// Replace the screen with a snapshot: the JSON form of
    /// [`EmulatorStateV1`] that pmuxd's pane stream sends. Scrollback, modes
    /// and the cursor come from the snapshot; the view returns to the live
    /// bottom with no selection, and every row is redrawn. On error the
    /// terminal is unchanged.
    pub fn restore(&mut self, json: &[u8]) -> Result<(), String> {
        check_snapshot_size(json.len())?;
        let state: EmulatorStateV1 =
            serde_json::from_slice(json).map_err(|error| format!("snapshot: {error}"))?;
        let mut emulator =
            Emulator::import_state(state).map_err(|error| format!("snapshot: {error}"))?;
        emulator.set_color_query_palette(self.palette.query_colors());
        self.emulator = emulator;
        self.view_offset = 0;
        self.selection = None;
        self.saved_primary = None;
        self.all_dirty = true;
        Ok(())
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        let screen = self.emulator.screen();
        let (scrolled, history, was_alt, switches) = (
            screen.scrolled_lines(),
            screen.history_len(),
            screen.alt_active(),
            screen.alt_switches(),
        );
        self.emulator.feed(bytes);
        let screen = self.emulator.screen();
        let alt = screen.alt_active();
        if screen.alt_switches() != switches {
            // The alternate screen has no history, and a selection on it ends
            // with it, even when the program leaves and re-enters in one feed.
            // The primary view comes back as it was when the program leaves.
            if was_alt {
                self.selection = None;
            }
            if alt && !was_alt {
                self.saved_primary = Some(PrimaryView {
                    offset: std::mem::take(&mut self.view_offset),
                    selection: self.selection.take(),
                });
            } else if !alt && was_alt {
                if let Some(saved) = self.saved_primary.take() {
                    self.view_offset = saved.offset.min(screen.max_view_scroll());
                    self.selection = saved.selection;
                }
            }
            self.all_dirty = true;
        }
        // Only the primary screen scrolls into history.
        let lines = screen.scrolled_lines().saturating_sub(scrolled) as usize;
        if lines == 0 {
            return;
        }
        // Lines that fell off the top of a full history shift absolute rows down.
        let history_len = screen.history_len();
        let dropped = lines.saturating_sub(history_len.saturating_sub(history));
        let (offset, selection) = match self.saved_primary.as_mut() {
            Some(saved) => (&mut saved.offset, &mut saved.selection),
            None => (&mut self.view_offset, &mut self.selection),
        };
        if *offset > 0 {
            // Keep a scrolled-back view on the same lines.
            *offset = (*offset + lines).min(history_len);
            self.all_dirty = true;
        }
        if let Some(range) = selection.as_mut() {
            if dropped > range.start_row.min(range.end_row) {
                *selection = None;
            } else {
                range.start_row -= dropped;
                range.end_row -= dropped;
            }
            self.all_dirty = true;
        }
    }

    /// Scroll the view by `lines` (positive is up, into history). Returns
    /// whether the view moved.
    pub fn scroll_view(&mut self, lines: i32) -> bool {
        let max = self.emulator.screen().max_view_scroll() as i64;
        let next = (self.view_offset as i64 + i64::from(lines)).clamp(0, max) as usize;
        let moved = next != self.view_offset;
        if moved {
            self.view_offset = next;
            self.all_dirty = true;
        }
        moved
    }

    pub fn scroll_to_bottom(&mut self) -> bool {
        self.scroll_view(i32::MIN)
    }

    pub fn view_offset(&self) -> usize {
        self.view_offset
    }

    fn abs_row(&self, view_row: usize) -> usize {
        self.emulator
            .screen()
            .abs_row_at_view(self.view_offset, view_row)
    }

    /// Start a selection at a visible cell.
    pub fn select_start(&mut self, row: usize, column: usize) {
        let row = self.abs_row(row);
        self.selection = Some(CellRange {
            start_row: row,
            start_col: column,
            end_row: row,
            end_col: column,
        });
        self.all_dirty = true;
    }

    /// Move the selection's free end to a visible cell.
    pub fn select_extend(&mut self, row: usize, column: usize) {
        let row = self.abs_row(row);
        if let Some(range) = self.selection.as_mut() {
            range.end_row = row;
            range.end_col = column;
            self.all_dirty = true;
        }
    }

    /// Select the word under a visible cell (double click).
    pub fn select_word(&mut self, row: usize, column: usize) -> bool {
        let Some(range) = self
            .emulator
            .screen()
            .word_range_at_view(self.view_offset, row, column)
        else {
            return false;
        };
        let (start_row, end_row) = (self.abs_row(range.start_row), self.abs_row(range.end_row));
        self.selection = Some(CellRange {
            start_row,
            end_row,
            ..range
        });
        self.all_dirty = true;
        true
    }

    /// Select a whole visible line (triple click).
    pub fn select_line(&mut self, row: usize) {
        let abs = self.abs_row(row);
        let last = self.columns().saturating_sub(1);
        self.selection = Some(CellRange {
            start_row: abs,
            start_col: 0,
            end_row: abs,
            end_col: last,
        });
        self.all_dirty = true;
    }

    pub fn clear_selection(&mut self) {
        if self.selection.take().is_some() {
            self.all_dirty = true;
        }
    }

    pub fn has_selection(&self) -> bool {
        self.selection.is_some()
    }

    /// The selected text, lines joined with newlines and trailing spaces trimmed.
    pub fn selection_text(&self) -> String {
        self.selection
            .map(|range| self.emulator.screen().extract_text_abs(range.normalized()))
            .unwrap_or_default()
    }

    pub fn resize(&mut self, columns: usize, rows: usize) {
        self.emulator.resize(columns.max(1), rows.max(1));
    }

    /// Every visible row is redrawn in the new colours.
    pub fn set_palette(&mut self, palette: Palette) {
        self.emulator
            .set_color_query_palette(palette.query_colors());
        self.palette = palette;
        self.all_dirty = true;
    }

    pub fn columns(&self) -> usize {
        self.emulator.screen().columns()
    }

    pub fn rows(&self) -> usize {
        self.emulator.screen().rows()
    }

    /// Rows changed since the last call, ascending. Clears the damage.
    /// While scrolled back or after the view or selection changed, every row.
    pub fn take_dirty_rows(&mut self) -> Vec<u32> {
        let damage = self.emulator.take_damage();
        let rows = self.rows();
        if self.all_dirty || (self.view_offset > 0 && damage.dirty_row_count() > 0) {
            self.all_dirty = false;
            return (0..rows as u32).collect();
        }
        damage
            .dirty_rows()
            .filter(|&row| row < rows)
            .map(|row| row as u32)
            .collect()
    }

    /// One visible row: its text and its runs.
    ///
    /// Each run is [`RUN_STRIDE`] u32s: text start and length in UTF-16 code
    /// units (what `String.prototype.substr` takes), first column, column
    /// count, foreground, background and underline color as 0xRRGGBBAA, and
    /// flags ([`FLAG_BOLD`], [`FLAG_ITALIC`], [`FLAG_WIDE`], [`FLAG_SELECTED`],
    /// underline style). A run of cells with one style shares a run; a wide
    /// glyph gets its own. Rows follow the scrolled view.
    pub fn row_runs(&self, row: usize) -> (String, Vec<u32>) {
        let mut text = String::new();
        let mut runs: Vec<u32> = Vec::new();
        let screen = self.emulator.screen();
        if row >= self.rows() {
            return (text, runs);
        }
        let span = self.selected_span(row);
        let mut utf16 = 0u32;
        let mut column = 0u32;
        let mut glyph = String::new();
        let mut previous_wide = false;
        for col in 0..self.columns() {
            let cell = screen.view_cell(self.view_offset, row, col);
            if cell.wide_cont {
                // The lead cell already counted both columns.
                continue;
            }
            glyph.clear();
            cell.write_grapheme_into(&mut glyph);
            if glyph.is_empty() || glyph == "\0" {
                glyph.clear();
                glyph.push(' ');
            }
            let wide = cell.display_width() > 1;
            let (fg, bg, underline) = self.palette.colors(&cell.style);
            let selected = span.is_some_and(|(first, last)| (first..=last).contains(&col));
            let flag = flags(&cell.style, wide) | if selected { FLAG_SELECTED } else { 0 };
            let width = if wide { 2 } else { 1 };
            let units = glyph.encode_utf16().count() as u32;
            let len = runs.len();
            let joins = len >= RUN_STRIDE
                && !wide
                && !previous_wide
                && runs[len - 4..] == [fg, bg, underline, flag];
            if joins {
                runs[len - RUN_STRIDE + 1] += units;
                runs[len - RUN_STRIDE + 3] += width;
            } else {
                runs.extend_from_slice(&[utf16, units, column, width, fg, bg, underline, flag]);
            }
            text.push_str(&glyph);
            utf16 += units;
            column += width;
            previous_wide = wide;
        }
        (text, runs)
    }

    /// Selected columns of a visible row, computed once per row. Same rule
    /// as the native app (`Screen::selection_covers_abs_at_view`): a one-row
    /// selection is geometric; in a multi-row one each line's span stops at
    /// its last non-space cell, and an all-space line keeps its full span.
    fn selected_span(&self, row: usize) -> Option<(usize, usize)> {
        let range = self.selection?.normalized();
        let abs = self.abs_row(row);
        if abs < range.start_row || abs > range.end_row {
            return None;
        }
        let last = self.columns().checked_sub(1)?;
        let first = if abs == range.start_row {
            range.start_col
        } else {
            0
        };
        let end = if abs == range.end_row {
            range.end_col
        } else {
            last
        };
        if first > last || first > end {
            return None;
        }
        let end = end.min(last);
        if range.start_row == range.end_row {
            return Some((first, end));
        }
        let screen = self.emulator.screen();
        let content = (first..=end).rev().find(|&col| {
            let cell = screen.view_cell(self.view_offset, row, col);
            !cell.wide_cont && !matches!(cell.character, ' ' | '\0')
        });
        Some((first, content.unwrap_or(end)))
    }

    pub fn cursor(&self) -> CursorState {
        let position = self.emulator.screen().cursor();
        CursorState {
            row: position.row,
            column: position.column,
            visible: self.emulator.cursor_visible() && self.view_offset == 0,
            shape: match self.emulator.cursor_shape() {
                CursorShape::Block => 0,
                CursorShape::Underline => 1,
                CursorShape::Bar => 2,
            },
            blink: self.emulator.cursor_blink(),
        }
    }

    pub fn input_modes(&self) -> InputModes {
        InputModes {
            kitty_flags: self.emulator.keyboard_flags(),
            modify_other_keys: self.emulator.modify_other_keys(),
            cursor_keys_app: self.emulator.cursor_keys_app(),
            bracketed_paste: self.emulator.bracketed_paste(),
        }
    }

    /// The bytes a key press sends the program, from the desktop app's
    /// encoder and this terminal's keyboard modes. `key` and `code` are a
    /// browser `KeyboardEvent`'s values. `None` when the key writes nothing.
    pub fn encode_key(&self, key: &str, code: &str, mods: Mods) -> Option<Vec<u8>> {
        let modes = self.input_modes();
        encode::encode(
            encode::Key::from_key_value(key),
            encode::Code::from_name(code),
            None,
            mods,
            encode::Modes {
                kitty_flags: modes.kitty_flags,
                modify_other_keys: modes.modify_other_keys,
                cursor_keys_app: modes.cursor_keys_app,
            },
        )
    }

    /// Bytes the emulator owes the program (DSR, DA and similar replies), in order.
    pub fn take_replies(&mut self) -> Vec<u8> {
        self.emulator.take_pending_replies().concat()
    }

    pub fn take_title(&mut self) -> Option<String> {
        self.emulator.take_pending_title()
    }

    pub fn take_bell(&mut self) -> bool {
        self.emulator.take_pending_bell()
    }
}

#[cfg(test)]
mod tests;
