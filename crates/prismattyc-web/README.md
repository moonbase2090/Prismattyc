# prismattyc-web

The terminal emulator for a browser page. The page gets a PTY byte stream from
somewhere else, feeds it to this crate, and redraws the rows it reports as
changed. It uses the native app's emulator, built without its PTY code.

## API

`Terminal` (wasm-bindgen) wraps `PageTerminal`:

- `feed(bytes)` and `resize(columns, rows)`
- `take_dirty_rows()`: the rows changed since the last call
- `row_text(row)` and `row_runs(row)`: a row's text, plus 8 u32s per run:
  - the text start and length in UTF-16 units
  - the first column and the column count
  - the foreground, background and underline colours as 0xRRGGBBAA
  - flags: bold, italic, wide, selected, and the underline style
- `cursor()`: `[row, column, visible, shape, blink]`
- `input_modes()`: `[kitty_flags, modify_other_keys, cursor_keys_app, bracketed_paste]`
- `take_replies()`: bytes to write back to the program, such as DSR and DA answers
- `take_title()` and `take_bell()`
- `set_palette([fg, bg, ansi0..ansi15])`
- `scroll_view(lines)`, `scroll_to_bottom()` and `view_offset()`: a scrolled-back view.
  Positive lines scroll up into history. Rows follow the view, and a view that is
  scrolled back stays on the same lines while output arrives.
- `select_start`, `select_extend`, `select_word`, `select_line`, `clear_selection`,
  `has_selection` and `selection_text()`: a selection kept in history rows, so it
  survives scrolling. Selected cells carry the selected flag in their runs.

## Build for a page

```sh
cargo build -p prismattyc-web --release --target wasm32-unknown-unknown
wasm-bindgen --target web --out-dir pkg target/wasm32-unknown-unknown/release/prismattyc_web.wasm
```

Use the `wasm-bindgen` CLI version that matches the crate in `Cargo.lock`.
