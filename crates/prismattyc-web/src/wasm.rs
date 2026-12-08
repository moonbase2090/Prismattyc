//! `wasm_bindgen` surface for the page (wasm32 only).
use wasm_bindgen::prelude::*;

use crate::{PageTerminal, Palette};

/// The largest snapshot `Terminal.restore` accepts, in bytes, so the page can
/// refuse a pane stream's snapshot before joining its pieces.
#[wasm_bindgen]
pub fn snapshot_limit() -> usize {
    crate::MAX_SNAPSHOT_BYTES
}

/// The page's handle. Methods mirror [`PageTerminal`].
#[wasm_bindgen]
pub struct Terminal(PageTerminal);

#[wasm_bindgen]
impl Terminal {
    #[wasm_bindgen(constructor)]
    pub fn new(columns: usize, rows: usize, scrollback: usize) -> Terminal {
        Terminal(PageTerminal::new(columns, rows, scrollback))
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.0.feed(bytes);
    }

    /// Replace the screen with a pane-stream snapshot (JSON). Throws and
    /// leaves the terminal unchanged when the snapshot does not import or is
    /// over [`snapshot_limit`]. The size is checked before the bytes are
    /// copied into Wasm memory.
    pub fn restore(&mut self, json: &js_sys::Uint8Array) -> Result<(), JsError> {
        crate::check_snapshot_size(json.length() as usize)
            .map_err(|message| JsError::new(&message))?;
        self.0
            .restore(&json.to_vec())
            .map_err(|message| JsError::new(&message))
    }

    pub fn resize(&mut self, columns: usize, rows: usize) {
        self.0.resize(columns, rows);
    }

    /// `[foreground, background, ansi0..ansi15]` as 0xRRGGBBAA. Returns false
    /// and keeps the old palette unless there are exactly 18 entries.
    pub fn set_palette(&mut self, values: &[u32]) -> bool {
        match Palette::from_slice(values) {
            Some(palette) => {
                self.0.set_palette(palette);
                true
            }
            None => false,
        }
    }

    pub fn columns(&self) -> usize {
        self.0.columns()
    }

    pub fn rows(&self) -> usize {
        self.0.rows()
    }

    pub fn take_dirty_rows(&mut self) -> Vec<u32> {
        self.0.take_dirty_rows()
    }

    pub fn row_text(&self, row: usize) -> String {
        self.0.row_runs(row).0
    }

    pub fn row_runs(&self, row: usize) -> Vec<u32> {
        self.0.row_runs(row).1
    }

    /// `[row, column, visible, shape, blink]`.
    pub fn cursor(&self) -> Vec<u32> {
        let c = self.0.cursor();
        vec![
            c.row as u32,
            c.column as u32,
            u32::from(c.visible),
            u32::from(c.shape),
            u32::from(c.blink),
        ]
    }

    /// `[kitty_flags, modify_other_keys, cursor_keys_app, bracketed_paste]`.
    pub fn input_modes(&self) -> Vec<u32> {
        let m = self.0.input_modes();
        vec![
            u32::from(m.kitty_flags),
            u32::from(m.modify_other_keys),
            u32::from(m.cursor_keys_app),
            u32::from(m.bracketed_paste),
        ]
    }

    /// The bytes for a `keydown`, as the desktop app sends them, or
    /// `undefined` when the key writes nothing. `key` and `code` are the
    /// event's `key` and `code`; `meta` is Command on a Mac.
    pub fn encode_key(
        &self,
        key: &str,
        code: &str,
        ctrl: bool,
        shift: bool,
        alt: bool,
        meta: bool,
    ) -> Option<Vec<u8>> {
        self.0.encode_key(
            key,
            code,
            prismattyc_keys::Mods {
                ctrl,
                shift,
                alt,
                super_key: meta,
            },
        )
    }

    pub fn take_replies(&mut self) -> Vec<u8> {
        self.0.take_replies()
    }

    pub fn take_title(&mut self) -> Option<String> {
        self.0.take_title()
    }

    pub fn take_bell(&mut self) -> bool {
        self.0.take_bell()
    }

    /// Positive scrolls up into history. Returns whether the view moved.
    pub fn scroll_view(&mut self, lines: i32) -> bool {
        self.0.scroll_view(lines)
    }

    pub fn scroll_to_bottom(&mut self) -> bool {
        self.0.scroll_to_bottom()
    }

    pub fn view_offset(&self) -> usize {
        self.0.view_offset()
    }

    pub fn select_start(&mut self, row: usize, column: usize) {
        self.0.select_start(row, column);
    }

    pub fn select_extend(&mut self, row: usize, column: usize) {
        self.0.select_extend(row, column);
    }

    pub fn select_word(&mut self, row: usize, column: usize) -> bool {
        self.0.select_word(row, column)
    }

    pub fn select_line(&mut self, row: usize) {
        self.0.select_line(row);
    }

    pub fn clear_selection(&mut self) {
        self.0.clear_selection();
    }

    pub fn has_selection(&self) -> bool {
        self.0.has_selection()
    }

    pub fn selection_text(&self) -> String {
        self.0.selection_text()
    }
}
