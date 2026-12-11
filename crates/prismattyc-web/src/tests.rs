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
fn a_palette_change_redraws_rows_already_drawn() {
    let mut terminal = PageTerminal::new(4, 2, 0);
    terminal.feed(b"ab\r\ncd");
    let _ = terminal.take_dirty_rows();
    assert!(terminal.take_dirty_rows().is_empty());
    let mut values = vec![0x11111111, 0x22222222];
    values.extend((0..16).map(|i| 0x0100_0000 * (i + 1)));
    terminal.set_palette(Palette::from_slice(&values).expect("18 entries"));
    assert_eq!(terminal.take_dirty_rows(), vec![0, 1]);
    assert_eq!(runs(&terminal, 0).1[0][4], 0x11111111);
}

#[test]
fn osc_color_queries_use_the_browser_palette_without_changing_it() {
    let mut terminal = PageTerminal::new(4, 1, 0);
    let mut palette = Palette {
        foreground: 0x123456ff,
        background: 0x789abcff,
        ..Palette::default()
    };
    palette.ansi[2] = 0x010203ff;
    terminal.set_palette(palette);
    terminal.feed(b"\x1b]10;?;?;?\x1b");
    assert!(terminal.take_replies().is_empty());
    terminal.feed(b"\\\x1b]4;2;?;196;?;2;#ffffff;256;?\x07\x1b]4;2;?\x9c");
    assert_eq!(
        terminal.take_replies(),
        b"\x1b]10;rgb:1212/3434/5656\x1b\\\x1b]11;rgb:7878/9a9a/bcbc\x1b\\\x1b]12;rgb:1212/3434/5656\x1b\\\x1b]4;2;rgb:0101/0202/0303\x07\x1b]4;196;rgb:ffff/0000/0000\x07\x1b]4;2;rgb:0101/0202/0303\x9c"
    );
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

fn lines(terminal: &mut PageTerminal, from: u32, to: u32) {
    for i in from..=to {
        terminal.feed(format!("line {i}\r\n").as_bytes());
    }
}

#[test]
fn scrolling_back_shows_history_hides_the_cursor_and_returns_to_live() {
    let mut terminal = PageTerminal::new(20, 3, 100);
    lines(&mut terminal, 1, 10);
    let _ = terminal.take_dirty_rows();
    assert!(terminal.row_runs(0).0.starts_with("line 9"));
    assert!(terminal.scroll_view(2));
    assert_eq!(
        terminal.take_dirty_rows(),
        vec![0, 1, 2],
        "a moved view redraws every row"
    );
    assert!(terminal.row_runs(0).0.starts_with("line 7"));
    assert!(!terminal.cursor().visible, "no cursor while scrolled back");
    assert!(terminal.scroll_to_bottom());
    assert!(terminal.row_runs(0).0.starts_with("line 9"));
    assert!(terminal.cursor().visible);
    assert!(!terminal.scroll_view(-1), "already at the live bottom");
}

#[test]
fn scrolling_stops_at_the_oldest_history_line() {
    let mut terminal = PageTerminal::new(20, 3, 100);
    lines(&mut terminal, 1, 5);
    assert!(terminal.scroll_view(1000));
    assert_eq!(terminal.view_offset(), 3, "history holds lines 1 to 3");
    assert!(terminal.row_runs(0).0.starts_with("line 1"));
}

#[test]
fn a_scrolled_back_view_stays_on_its_lines_while_output_arrives() {
    let mut terminal = PageTerminal::new(20, 3, 100);
    lines(&mut terminal, 1, 10);
    terminal.scroll_view(4);
    let before = terminal.row_runs(0).0;
    lines(&mut terminal, 11, 12);
    assert_eq!(terminal.row_runs(0).0, before);
    assert_eq!(terminal.view_offset(), 6);
}

#[test]
fn a_selection_across_lines_copies_text_and_marks_its_cells() {
    let mut terminal = PageTerminal::new(20, 4, 100);
    terminal.feed(b"alpha beta\r\ngamma delta\r\n");
    terminal.select_start(0, 6);
    terminal.select_extend(1, 4);
    assert_eq!(terminal.selection_text(), "beta\ngamma");
    let (_, row0) = runs(&terminal, 0);
    let selected: Vec<_> = row0
        .iter()
        .filter(|r| r[7] & FLAG_SELECTED != 0)
        .map(|r| (r[2], r[3]))
        .collect();
    assert_eq!(selected, vec![(6, 4)], "columns 6 to 9 of the first row");
    terminal.clear_selection();
    assert!(!terminal.has_selection());
    assert_eq!(terminal.selection_text(), "");
}

#[test]
fn word_and_line_selection_pick_whole_units() {
    let mut terminal = PageTerminal::new(20, 3, 100);
    terminal.feed(b"cargo build --release");
    assert!(terminal.select_word(0, 2));
    assert_eq!(terminal.selection_text(), "cargo");
    terminal.select_line(0);
    assert_eq!(
        terminal.selection_text(),
        "cargo build --releas",
        "the 20-column row"
    );
}

#[test]
fn a_selection_keeps_its_text_when_the_view_scrolls() {
    let mut terminal = PageTerminal::new(20, 3, 100);
    lines(&mut terminal, 1, 10);
    terminal.select_start(0, 0);
    terminal.select_extend(0, 5);
    assert_eq!(terminal.selection_text(), "line 9");
    terminal.scroll_view(3);
    assert_eq!(terminal.selection_text(), "line 9");
    lines(&mut terminal, 11, 12);
    assert_eq!(
        terminal.selection_text(),
        "line 9",
        "new output does not move it"
    );
}

#[test]
fn a_selection_whose_lines_leave_a_full_history_is_cleared() {
    let mut terminal = PageTerminal::new(20, 2, 3);
    lines(&mut terminal, 1, 6);
    // History holds lines 3 to 5; select line 4, one above the oldest.
    terminal.scroll_view(2);
    terminal.select_start(0, 0);
    terminal.select_extend(0, 5);
    let first = terminal.selection_text();
    assert_eq!(first, "line 4");
    lines(&mut terminal, 7, 7);
    assert_eq!(
        terminal.selection_text(),
        first,
        "one line dropped: the selection moves with its text"
    );
    lines(&mut terminal, 8, 12);
    assert!(!terminal.has_selection(), "its line left the history");
}

#[test]
fn selected_cells_match_the_native_selection_rule() {
    let mut terminal = PageTerminal::new(16, 5, 100);
    terminal.feed("one two\r\n\r\n   indented  \r\nwide \u{6f22}\u{5b57} end\r\nlast".as_bytes());
    let cases = [
        ((0, 4), (3, 6)),
        ((0, 2), (0, 9)),
        ((1, 0), (4, 2)),
        ((3, 3), (2, 1)),
    ];
    for (start, end) in cases {
        terminal.select_start(start.0, start.1);
        terminal.select_extend(end.0, end.1);
        let range = terminal.selection.expect("selection").normalized();
        let screen = terminal.emulator.screen();
        for row in 0..terminal.rows() {
            let span = terminal.selected_span(row);
            for col in 0..terminal.columns() {
                let native = screen.selection_covers_abs_at_view(0, range, row, col);
                let ours = span.is_some_and(|(a, b)| (a..=b).contains(&col));
                assert_eq!(
                    ours, native,
                    "start {start:?} end {end:?} row {row} col {col}"
                );
            }
        }
    }
}

fn select_one_scrolled_back(terminal: &mut PageTerminal) {
    terminal.feed(b"zero\r\none\r\ntwo\r\nthree\r\nfour\r\nfive\r\n$ ");
    assert!(terminal.scroll_view(3));
    assert_eq!(terminal.row_runs(0).0.trim_end(), "one");
    assert!(terminal.select_word(0, 1));
    assert_eq!(terminal.selection_text(), "one");
}

#[test]
fn the_alternate_screen_starts_live_and_gives_back_the_primary_view() {
    let mut terminal = PageTerminal::new(10, 3, 100);
    select_one_scrolled_back(&mut terminal);
    terminal.feed(b"\x1b[?1049h\x1b[Hvim\x1b[?25h");
    assert_eq!(terminal.view_offset(), 0);
    assert_eq!(terminal.row_runs(0).0.trim_end(), "vim");
    assert!(terminal.cursor().visible, "the program's cursor shows");
    assert!(!terminal.has_selection());
    assert_eq!(terminal.selection_text(), "");
    assert!(
        !terminal.scroll_view(1),
        "no history on the alternate screen"
    );
    let _ = terminal.take_dirty_rows();
    terminal.feed(b"\x1b[?1049l");
    assert_eq!(terminal.take_dirty_rows(), vec![0, 1, 2]);
    assert_eq!(terminal.view_offset(), 3);
    assert_eq!(terminal.row_runs(0).0.trim_end(), "one");
    assert_eq!(terminal.selection_text(), "one");
}

#[test]
fn primary_output_in_the_same_chunk_as_the_switch_keeps_the_saved_view_on_its_lines() {
    let mut terminal = PageTerminal::new(10, 3, 100);
    select_one_scrolled_back(&mut terminal);
    terminal.feed(b"ls\r\nsix\r\n$ \x1b[?1049hvim");
    terminal.feed(b"\x1b[?1049l");
    assert_eq!(terminal.view_offset(), 5, "two primary lines arrived");
    assert_eq!(terminal.row_runs(0).0.trim_end(), "one");
    assert_eq!(terminal.selection_text(), "one");
}

#[test]
fn a_selection_on_the_alternate_screen_ends_when_it_is_left_and_reentered_in_one_feed() {
    let mut terminal = PageTerminal::new(10, 3, 100);
    terminal.feed(b"\x1b[?1049h\x1b[Hfirst");
    assert!(terminal.select_word(0, 1));
    assert_eq!(terminal.selection_text(), "first");
    terminal.feed(b"\x1b[?1049l\x1b[?1049h\x1b[Hsecond");
    assert_eq!(terminal.row_runs(0).0.trim_end(), "second");
    assert!(!terminal.has_selection());
    assert_eq!(terminal.selection_text(), "");
}

#[test]
fn a_program_that_opens_and_closes_the_alternate_screen_in_one_feed_leaves_the_primary_view() {
    let mut terminal = PageTerminal::new(10, 3, 100);
    select_one_scrolled_back(&mut terminal);
    let _ = terminal.take_dirty_rows();
    terminal.feed(b"\x1b[?1049hvim\x1b[?1049l");
    assert_eq!(terminal.take_dirty_rows(), vec![0, 1, 2]);
    assert_eq!(terminal.view_offset(), 3);
    assert_eq!(terminal.selection_text(), "one");
}

/// The JSON a pane stream sends: the emulator's exported state.
fn snapshot_of(bytes: &[u8], columns: usize, rows: usize, scrollback: usize) -> Vec<u8> {
    let mut emulator = Emulator::new(columns, rows, scrollback);
    emulator.feed(bytes);
    serde_json::to_vec(&emulator.export_state().unwrap()).unwrap()
}

fn all_runs(terminal: &PageTerminal) -> Vec<(String, Vec<[u32; RUN_STRIDE]>)> {
    (0..terminal.rows())
        .map(|row| runs(terminal, row))
        .collect()
}

#[test]
fn a_restored_snapshot_then_the_rest_of_the_stream_matches_the_whole_stream() {
    let mut before = Vec::new();
    for line in 0..12 {
        before.extend_from_slice(format!("\x1b[1;3{}mline {line}\x1b[0m\r\n", line % 8).as_bytes());
    }
    before.extend_from_slice(b"\x1b[?2004h\x1b[?1h\x1b[>1u\x1b[5 q$ ");
    let after: &[u8] = b"ls\r\n\x1b[42mok\x1b[0m\r\n$ \x1b[3D";

    let mut whole = PageTerminal::new(24, 6, 100);
    whole.feed(&before);
    whole.feed(after);

    // The page starts at its own size; the snapshot brings the pane's.
    let mut restored = PageTerminal::new(80, 24, 100);
    restored.restore(&snapshot_of(&before, 24, 6, 100)).unwrap();
    assert_eq!((restored.columns(), restored.rows()), (24, 6));
    restored.feed(after);

    assert_eq!(all_runs(&restored), all_runs(&whole));
    assert_eq!(restored.cursor(), whole.cursor());
    assert_eq!(restored.input_modes(), whole.input_modes());
    assert!(restored.input_modes().bracketed_paste);
    assert!(restored.input_modes().cursor_keys_app);
    assert_eq!(restored.input_modes().kitty_flags, 1);
    assert!(restored.cursor().blink);
}

#[test]
fn a_restored_snapshot_keeps_the_panes_scrollback() {
    let mut bytes = Vec::new();
    for line in 0..30 {
        bytes.extend_from_slice(format!("line {line}\r\n").as_bytes());
    }
    let mut terminal = PageTerminal::new(20, 5, 100);
    terminal.restore(&snapshot_of(&bytes, 20, 5, 100)).unwrap();
    assert!(terminal.scroll_view(1000));
    assert!(runs(&terminal, 0).0.starts_with("line 0"));
    terminal.scroll_to_bottom();
    assert!(runs(&terminal, 3).0.starts_with("line 29"));
}

#[test]
fn restore_returns_to_the_live_view_with_no_selection_and_redraws_every_row() {
    let mut terminal = PageTerminal::new(20, 4, 100);
    for line in 0..10 {
        terminal.feed(format!("old {line}\r\n").as_bytes());
    }
    terminal.scroll_view(3);
    terminal.select_start(0, 0);
    terminal.select_extend(1, 3);
    let _ = terminal.take_dirty_rows();

    terminal
        .restore(&snapshot_of(b"new screen", 20, 4, 100))
        .unwrap();
    assert_eq!(terminal.view_offset(), 0);
    assert!(!terminal.has_selection());
    assert_eq!(terminal.take_dirty_rows(), vec![0, 1, 2, 3]);
    assert!(runs(&terminal, 0).0.starts_with("new screen"));
}

#[test]
fn a_snapshot_that_does_not_import_leaves_the_terminal_as_it_was() {
    let mut terminal = PageTerminal::new(20, 4, 100);
    terminal.feed(b"keep me");
    let before = all_runs(&terminal);

    assert!(terminal.restore(b"{\"format_version\":").is_err());

    let mut state: serde_json::Value =
        serde_json::from_slice(&snapshot_of(b"other", 30, 8, 100)).unwrap();
    state["format_version"] = serde_json::json!(99);
    let error = terminal
        .restore(&serde_json::to_vec(&state).unwrap())
        .unwrap_err();
    assert!(error.contains("99"), "{error}");

    assert_eq!((terminal.columns(), terminal.rows()), (20, 4));
    assert_eq!(all_runs(&terminal), before);
}

/// A real snapshot padded with trailing JSON whitespace to `len` bytes.
fn snapshot_padded_to(len: usize) -> Vec<u8> {
    let mut json = snapshot_of(b"\x1b[1mfrom the pane\x1b[0m", 30, 5, 100);
    assert!(json.len() < len);
    json.resize(len, b' ');
    json
}

#[test]
fn a_snapshot_of_exactly_the_limit_restores_and_one_byte_more_is_refused() {
    let mut terminal = PageTerminal::new(20, 4, 100);
    terminal.feed(b"keep me");
    let before = all_runs(&terminal);

    let mut json = snapshot_padded_to(MAX_SNAPSHOT_BYTES + 1);
    let error = terminal.restore(&json).unwrap_err();
    assert!(error.contains("limit"), "{error}");
    assert_eq!((terminal.columns(), terminal.rows()), (20, 4));
    assert_eq!(all_runs(&terminal), before);

    json.truncate(MAX_SNAPSHOT_BYTES);
    terminal.restore(&json).unwrap();
    assert_eq!((terminal.columns(), terminal.rows()), (30, 5));
    assert!(runs(&terminal, 0).0.starts_with("from the pane"));
}

#[test]
fn keys_encode_with_the_modes_the_program_set() {
    use prismattyc_keys::Mods;
    let ctrl = Mods {
        ctrl: true,
        ..Mods::NONE
    };
    let mut terminal = PageTerminal::new(20, 4, 0);
    let key = |t: &PageTerminal, key: &str, code: &str, mods: Mods| t.encode_key(key, code, mods);

    assert_eq!(
        key(&terminal, "c", "KeyC", ctrl).as_deref(),
        Some(&[0x03][..])
    );
    assert_eq!(key(&terminal, "Shift", "ShiftLeft", Mods::NONE), None);
    assert_eq!(
        key(&terminal, "ArrowUp", "ArrowUp", Mods::NONE).as_deref(),
        Some(&b"\x1b[A"[..])
    );
    assert_eq!(
        key(&terminal, "Enter", "Enter", ctrl).as_deref(),
        Some(&b"\x1b[27;5;13~"[..])
    );

    // DECCKM: unmodified arrows switch to SS3.
    terminal.feed(b"\x1b[?1h");
    assert_eq!(
        key(&terminal, "ArrowUp", "ArrowUp", Mods::NONE).as_deref(),
        Some(&b"\x1bOA"[..])
    );

    // modifyOtherKeys level 1 leaves Ctrl+Enter as CR.
    terminal.feed(b"\x1b[>4;1m");
    assert_eq!(
        key(&terminal, "Enter", "Enter", ctrl).as_deref(),
        Some(&b"\r"[..])
    );

    // Kitty report-all wins over modifyOtherKeys and DECCKM's Enter rules.
    terminal.feed(b"\x1b[>9u");
    assert_eq!(
        key(&terminal, "Enter", "Enter", ctrl).as_deref(),
        Some(&b"\x1b[13;5u"[..])
    );
    // Kitty disambiguate keeps arrows in CSI form under DECCKM.
    assert_eq!(
        key(&terminal, "ArrowUp", "ArrowUp", Mods::NONE).as_deref(),
        Some(&b"\x1b[A"[..])
    );
}
