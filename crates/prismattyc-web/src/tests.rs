use super::*;

fn runs(terminal: &PageTerminal, row: usize) -> (String, Vec<[u32; RUN_STRIDE]>) {
    let (text, flat) = terminal.row_runs(row);
    let runs = flat
        .chunks(RUN_STRIDE)
        .map(|chunk| chunk.try_into().unwrap())
        .collect();
    (text, runs)
}

#[test]
fn a_typed_character_dirties_only_its_row() {
    let mut terminal = PageTerminal::new(20, 5, 100);
    terminal.feed(b"$ ");
    let _ = terminal.take_dirty_rows();
    terminal.feed(b"\r\n\r\nx");
    let _ = terminal.take_dirty_rows();
    terminal.feed(b"y");
    assert_eq!(terminal.take_dirty_rows(), vec![2]);
    assert!(
        terminal.take_dirty_rows().is_empty(),
        "damage is taken once"
    );
}

#[test]
fn runs_split_where_the_style_changes_and_carry_resolved_colors() {
    let mut terminal = PageTerminal::new(12, 2, 0);
    // "ab" default, "cd" bold red (ANSI 1) on 256-color 21, then "ef" default.
    terminal.feed(b"ab\x1b[1;31;48;5;21mcd\x1b[0mef");
    let (text, runs) = runs(&terminal, 0);
    assert!(text.starts_with("abcdef"));
    let palette = Palette::default();
    assert_eq!(
        runs[0][..4],
        [0, 2, 0, 2],
        "first run: text 0..2, columns 0..2"
    );
    assert_eq!(runs[0][4..6], [palette.foreground, palette.background]);
    assert_eq!(runs[1][..4], [2, 2, 2, 2]);
    assert_eq!(runs[1][4], palette.ansi[1]);
    // Index 21 is cube (0, 0, 5): pure blue at full level.
    assert_eq!(runs[1][5], 0x0000ffff);
    assert_eq!(runs[1][7] & FLAG_BOLD, FLAG_BOLD);
    assert_eq!(runs[2][2], 4, "default style resumes at column 4");
    assert_eq!(runs[2][7] & FLAG_BOLD, 0);
}

#[test]
fn inverse_swaps_resolved_colors_and_truecolor_passes_through() {
    let mut terminal = PageTerminal::new(8, 1, 0);
    terminal.feed(b"\x1b[38;2;1;2;3;7mX");
    let (_, runs) = runs(&terminal, 0);
    assert_eq!(
        runs[0][5], 0x010203ff,
        "the foreground became the background"
    );
    assert_eq!(runs[0][4], Palette::default().background);
}

#[test]
fn a_wide_glyph_is_its_own_two_column_run() {
    let mut terminal = PageTerminal::new(10, 1, 0);
    terminal.feed("a\u{6f22}b".as_bytes());
    let (text, runs) = runs(&terminal, 0);
    assert!(text.starts_with("a\u{6f22}b"));
    assert_eq!(runs[0][..4], [0, 1, 0, 1]);
    assert_eq!(runs[1][..4], [1, 1, 1, 2], "one UTF-16 unit, two columns");
    assert_eq!(runs[1][7] & FLAG_WIDE, FLAG_WIDE);
    assert_eq!(runs[2][2], 3, "the next cell starts after both columns");
}

#[test]
fn combining_marks_stay_with_their_base_in_one_column() {
    let mut terminal = PageTerminal::new(6, 1, 0);
    terminal.feed("e\u{301}x".as_bytes());
    let (text, runs) = runs(&terminal, 0);
    assert!(text.starts_with("e\u{301}x"));
    assert_eq!(runs.len(), 1, "same style: one run");
    assert_eq!(runs[0][1], 7, "e, mark, x and four blanks in UTF-16");
    assert_eq!(runs[0][3], 6, "six columns");
}

#[test]
fn underline_style_and_color_are_reported() {
    let mut terminal = PageTerminal::new(6, 1, 0);
    terminal.feed(b"\x1b[4:3;58;2;9;8;7mu");
    let (_, runs) = runs(&terminal, 0);
    assert_eq!((runs[0][7] >> UNDERLINE_SHIFT) & 7, 3, "curly");
    assert_eq!(runs[0][6], 0x090807ff);
}

#[test]
fn a_custom_palette_recolors_ansi_and_defaults() {
    let mut terminal = PageTerminal::new(4, 1, 0);
    let mut values = vec![0x11111111, 0x22222222];
    values.extend((0..16).map(|i| 0x0100_0000 * (i + 1)));
    terminal.set_palette(Palette::from_slice(&values).expect("18 entries"));
    terminal.feed(b"\x1b[32mg");
    let (_, runs) = runs(&terminal, 0);
    assert_eq!(runs[0][4], 0x0300_0000, "ANSI 2 from the palette");
    assert_eq!(
        runs[0][5], 0x22222222,
        "default background from the palette"
    );
    assert!(Palette::from_slice(&values[..17]).is_none());
}

#[test]
fn cursor_follows_output_and_visibility_and_shape_modes() {
    let mut terminal = PageTerminal::new(10, 3, 0);
    terminal.feed(b"ab\r\nc");
    let cursor = terminal.cursor();
    assert_eq!((cursor.row, cursor.column, cursor.visible), (1, 1, true));
    terminal.feed(b"\x1b[?25l\x1b[6 q");
    let cursor = terminal.cursor();
    assert!(!cursor.visible);
    assert_eq!(cursor.shape, 2, "steady bar");
}

#[test]
fn device_attribute_queries_produce_replies_for_the_program() {
    let mut terminal = PageTerminal::new(10, 3, 0);
    terminal.feed(b"\x1b[6n");
    assert_eq!(terminal.take_replies(), b"\x1b[1;1R");
    assert!(terminal.take_replies().is_empty());
}

#[test]
fn input_modes_report_application_cursor_and_bracketed_paste() {
    let mut terminal = PageTerminal::new(10, 3, 0);
    assert_eq!(terminal.input_modes(), InputModes::default());
    terminal.feed(b"\x1b[?1h\x1b[?2004h");
    let modes = terminal.input_modes();
    assert!(modes.cursor_keys_app);
    assert!(modes.bracketed_paste);
}

#[test]
fn resize_changes_the_grid_and_title_and_bell_are_taken_once() {
    let mut terminal = PageTerminal::new(10, 3, 0);
    terminal.resize(30, 7);
    assert_eq!((terminal.columns(), terminal.rows()), (30, 7));
    terminal.feed(b"\x1b]2;build\x07\x07");
    assert_eq!(terminal.take_title().as_deref(), Some("build"));
    assert_eq!(terminal.take_title(), None);
    assert!(terminal.take_bell());
    assert!(!terminal.take_bell());
}
