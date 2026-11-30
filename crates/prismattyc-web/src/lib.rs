//! Terminal core for a browser page.
//!
//! The page receives a PTY byte stream from elsewhere, feeds it here, and
//! draws the rows this core reports as changed. Everything that touches the
//! DOM stays in the page; this crate only turns bytes into rows of styled
//! runs, so it is the same emulator as the native app and tests run natively.
//! The `wasm_bindgen` surface is in [`wasm`] (wasm32 only).

use prismattyc_core::{Color, Style, UnderlineStyle};
use prismattyc_emulator::{CursorShape, Emulator};

#[cfg(target_arch = "wasm32")]
mod wasm;

/// u32 fields per run in [`PageTerminal::row_runs`].
pub const RUN_STRIDE: usize = 8;

/// Run flag bits.
pub const FLAG_BOLD: u32 = 1;
pub const FLAG_ITALIC: u32 = 1 << 1;
/// The run is one double-width glyph covering two columns.
pub const FLAG_WIDE: u32 = 1 << 2;
/// Underline style in bits 3..=5: 0 none, 1 single, 2 double, 3 curly, 4 dotted, 5 dashed.
pub const UNDERLINE_SHIFT: u32 = 3;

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
        match n {
            0..=15 => self.ansi[usize::from(n)],
            16..=231 => {
                let i = n - 16;
                let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
                rgba(level(i / 36), level((i / 6) % 6), level(i % 6))
            }
            232..=255 => {
                let v = 8 + (n - 232) * 10;
                rgba(v, v, v)
            }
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
}

impl PageTerminal {
    pub fn new(columns: usize, rows: usize, scrollback: usize) -> Self {
        #[cfg(target_arch = "wasm32")]
        reserve_history_memory(columns.max(1), rows.max(1), scrollback);
        Self {
            emulator: Emulator::new(columns.max(1), rows.max(1), scrollback),
            palette: Palette::default(),
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.emulator.feed(bytes);
    }

    pub fn resize(&mut self, columns: usize, rows: usize) {
        self.emulator.resize(columns.max(1), rows.max(1));
    }

    pub fn set_palette(&mut self, palette: Palette) {
        self.palette = palette;
    }

    pub fn columns(&self) -> usize {
        self.emulator.screen().columns()
    }

    pub fn rows(&self) -> usize {
        self.emulator.screen().rows()
    }

    /// Rows changed since the last call, ascending. Clears the damage.
    pub fn take_dirty_rows(&mut self) -> Vec<u32> {
        let damage = self.emulator.take_damage();
        let rows = self.rows();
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
    /// flags ([`FLAG_BOLD`], [`FLAG_ITALIC`], [`FLAG_WIDE`], underline style).
    /// A run of cells with one style shares a run; a wide glyph gets its own.
    pub fn row_runs(&self, row: usize) -> (String, Vec<u32>) {
        let mut text = String::new();
        let mut runs: Vec<u32> = Vec::new();
        let Some(cells) = self.emulator.screen().view_row(row) else {
            return (text, runs);
        };
        let mut utf16 = 0u32;
        let mut column = 0u32;
        let mut glyph = String::new();
        let mut previous_wide = false;
        for cell in cells {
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
            let flag = flags(&cell.style, wide);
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

    pub fn cursor(&self) -> CursorState {
        let position = self.emulator.screen().cursor();
        CursorState {
            row: position.row,
            column: position.column,
            visible: self.emulator.cursor_visible(),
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
