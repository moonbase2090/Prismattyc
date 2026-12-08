//! In-window launch splash for `prismattyc-host` — the same content as the
//! `prismattyc` CLI splash (shared via `prismattyc_core::splash`), rasterized
//! into the window instead of printed to a terminal. Shown on the first
//! window, including when sessions are already running or a workspace is
//! restored. Later windows skip it. `--no-splash`, `PRISMATTYC_NO_SPLASH=1`,
//! and config `splash = false` opt out. An explicit PROGRAM skips it, matching
//! the CLI splash.

use std::time::{Duration, Instant};

use prismattyc_core::git_suffix;
use prismattyc_core::splash::ART;
use prismattyc_core::splash::{
    art_frame, art_frame_width, art_static, day_of_year, frame_slot, slot_start_us, tip_index,
    Topic, ART_MARGIN_LEFT, INK, LINK, REPO_URL, TAGLINE, TIPS, WHATS_NEW,
};
#[cfg(test)]
use winit::keyboard::{Key, ModifiersState, NamedKey};

/// Which page the splash is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Main,
    Topic(Topic),
}

/// What a keypress decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Dismiss the splash and start using the session.
    Dismiss,
    /// Exit prismattyc-host before the session is used.
    Quit,
    /// Open a sub-page.
    Show(Topic),
    /// Return from a sub-page to the main page.
    Back,
}

/// Launch-splash overlay state.
#[derive(Debug, Clone, Copy)]
pub struct Splash {
    pub page: Page,
    pub tip: usize,
    /// Animation clock origin: the art plays from the moment the splash
    /// appeared (`prismattyc_core::splash::art_frame`).
    pub shown_at: Instant,
    /// The frame slot (`shown_at + slot * period`) of the last frame that
    /// marked the window dirty. Deadlines are absolute slots, so a late wake
    /// skips the slots it missed and never shifts the later ones.
    pub last_slot: u64,
    /// Config `splash_animation` (default true). Off: static art, no timer.
    pub animated: bool,
    /// True when walkthrough.json exists. Set when the splash is shown.
    pub resume: bool,
}

impl Splash {
    #[must_use]
    pub fn new(animated: bool) -> Self {
        Self {
            page: Page::Main,
            tip: tip_index(day_of_year()),
            shown_at: Instant::now(),
            last_slot: 0,
            animated,
            resume: false,
        }
    }

    /// Milliseconds since the splash appeared, rounded to nearest.
    #[must_use]
    pub fn elapsed_ms(&self) -> u64 {
        self.elapsed_us().saturating_add(500) / 1000
    }

    /// Microseconds since the splash appeared, on the monotonic clock.
    fn elapsed_us(&self) -> u64 {
        u64::try_from(self.shown_at.elapsed().as_micros()).unwrap_or(u64::MAX)
    }

    /// The animation clock for the current frame: `Some(elapsed)` on an
    /// animated main page, `None` when the art is static or a topic page
    /// is up (the rasterizer then draws plain glyphs, no rays).
    #[must_use]
    pub fn frame_clock(&self) -> Option<u64> {
        (self.animated && self.page == Page::Main).then(|| self.elapsed_ms())
    }

    /// Advance the frame clock. True when a new frame is due and the window
    /// should repaint. Only an animated main page ticks (topic pages have
    /// no art; a static splash never needs a timer).
    pub fn tick(&mut self) -> bool {
        if !self.animated || self.page != Page::Main {
            return false;
        }
        let slot = frame_slot(self.elapsed_us());
        if slot > self.last_slot {
            self.last_slot = slot;
            return true;
        }
        false
    }

    /// When the next frame is due, for the event loop's `WaitUntil`. None
    /// on topic pages or a static splash (nothing moves).
    #[must_use]
    pub fn next_frame_at(&self) -> Option<Instant> {
        if !self.animated || self.page != Page::Main {
            return None;
        }
        Some(self.shown_at + Duration::from_micros(slot_start_us(self.last_slot + 1)))
    }
}

/// Columns of breathing room on each side of the art frame.
const WINDOW_SIDE_PAD_COLS: usize = 6;
/// Rows of breathing room above and below the main page.
const WINDOW_VERTICAL_PAD_ROWS: usize = 3;

/// Initial window size, in cells, for a launch that shows the splash: at
/// least `base`, and wide/tall enough for the art frame and the main page
/// with padding.
#[must_use]
pub fn window_cells(base_cols: usize, base_rows: usize) -> (usize, usize) {
    let cols = art_frame_width() + 2 * WINDOW_SIDE_PAD_COLS;
    let rows = layout(Page::Main, "0.0.0", 0, None).len() + 2 * WINDOW_VERTICAL_PAD_ROWS;
    (cols.max(base_cols), rows.max(base_rows))
}

impl Default for Splash {
    fn default() -> Self {
        Self::new(true)
    }
}

/// True when the splash should appear on the first window.
///
/// CLI `--no-splash` and `PRISMATTYC_NO_SPLASH` hide the splash even when
/// config `splash` is true. Config `splash = false` hides it when CLI and
/// env do not suppress. An explicit PROGRAM skips the splash. Running
/// sessions, a restore choice, and a startup Space do not.
#[must_use]
pub fn should_show(
    no_splash_flag: bool,
    explicit_program: bool,
    env_no_splash: bool,
    config_splash: bool,
) -> bool {
    !no_splash_flag && !explicit_program && !env_no_splash && config_splash
}

/// Whether this launch shows the splash.
///
/// A first window shows it by default. Later windows, the config editor, and
/// the complete-update flow skip it. [`should_show`] applies the program and
/// opt-out gates. Session count is not an input: a launch with sessions
/// running uses the same decision as a launch with none.
#[must_use]
pub fn show_on_launch(
    first_window: bool,
    config_editor: bool,
    complete_update: bool,
    no_splash_flag: bool,
    explicit_program: bool,
    env_no_splash: bool,
    config_splash: bool,
) -> bool {
    first_window
        && !config_editor
        && !complete_update
        && should_show(
            no_splash_flag,
            explicit_program,
            env_no_splash,
            config_splash,
        )
}

/// Map a keypress given the current page. Mirrors the CLI keymap: on the
/// main page Enter/Esc dismiss, q quits, 1/2/3 open topics, Ctrl+C/Ctrl+D
/// quit; on a topic page any key goes back and the quit keys still quit.
/// Unmapped main-page keys return None (ignored, not forwarded).
#[must_use]
/// The splash action for a key under the default keymap (tests).
#[cfg(test)]
pub fn key_action(page: Page, key: &Key, modifiers: ModifiersState) -> Option<Action> {
    let overlay =
        crate::keybind::default_overlay_action(crate::keybind::Context::Splash, key, modifiers);
    action_for(page, overlay)
}

/// The splash action for the splash context's `overlay` action. On a topic
/// page every key but quit goes back.
pub fn action_for(page: Page, overlay: Option<&str>) -> Option<Action> {
    if overlay == Some("quit") {
        return Some(Action::Quit);
    }
    match page {
        Page::Topic(_) => Some(Action::Back),
        Page::Main => match overlay? {
            "dismiss" => Some(Action::Dismiss),
            "topic_1" => Some(Action::Show(Topic::WhatsNew)),
            "topic_2" => Some(Action::Show(Topic::Docs)),
            "topic_3" => Some(Action::Show(Topic::Changelog)),
            "topic_4" => Some(Action::Show(Topic::Walkthrough)),
            _ => None,
        },
    }
}

/// One styled run of text on a splash line.
pub type Span = (String, [u8; 3]);

pub(crate) const DIM: [u8; 3] = [0x80, 0x80, 0x80];
pub(crate) const ACCENT: [u8; 3] = [0x50, 0xc8, 0xff];

/// Build the visible lines for a page as styled spans. Art rows come from
/// the attract-mode animation at `Some(elapsed_ms)`, or the static art for
/// `None`, and expand to per-glyph spans so the rasterizer can paint each
/// cell's colour; empty lines are empty vecs. Pure, so tests pin the content.
#[must_use]
pub fn layout(page: Page, version: &str, tip: usize, elapsed_ms: Option<u64>) -> Vec<Vec<Span>> {
    layout_with_resume(page, version, tip, elapsed_ms, false)
}

/// Same as [`layout`], with splash item 4 as Resume when progress exists.
#[must_use]
pub fn layout_with_resume(
    page: Page,
    version: &str,
    tip: usize,
    elapsed_ms: Option<u64>,
    resume: bool,
) -> Vec<Vec<Span>> {
    let mut lines: Vec<Vec<Span>> = Vec::new();
    match page {
        Page::Main => {
            let art = match elapsed_ms {
                Some(ms) => art_frame(ms),
                None => art_static(),
            };
            for row in art {
                // Spaces carry INK and are never painted; they only advance.
                lines.push(
                    row.into_iter()
                        .map(|(ch, rgb)| (ch.to_string(), rgb))
                        .collect(),
                );
            }
            lines.push(vec![]);
            lines.push(vec![
                ("Prismattyc ".into(), INK),
                (format!("v{version}{}", git_suffix()), DIM),
                ("  —  ".into(), DIM),
                (TAGLINE.into(), INK),
            ]);
            lines.push(vec![]);
            lines.push(vec![
                ("tip: ".into(), ACCENT),
                (TIPS[tip % TIPS.len()].into(), DIM),
            ]);
            lines.push(vec![]);
            lines.push(vec![
                ("1.  ".into(), ACCENT),
                (format!("What's new in v{version}"), INK),
            ]);
            lines.push(vec![("2.  ".into(), ACCENT), ("Docs & tips".into(), INK)]);
            lines.push(vec![("3.  ".into(), ACCENT), ("Changelog".into(), INK)]);
            let topic4 = if resume {
                "Resume walkthrough"
            } else {
                "Walkthrough"
            };
            lines.push(vec![("4.  ".into(), ACCENT), (topic4.into(), INK)]);
            lines.push(vec![]);
            lines.push(vec![
                ("⏎".into(), ACCENT),
                ("  Start session      ".into(), INK),
                ("q".into(), ACCENT),
                ("  Quit".into(), INK),
            ]);
        }
        Page::Topic(Topic::WhatsNew) => {
            lines.push(vec![(format!("What's new in v{version}"), INK)]);
            lines.push(vec![]);
            for item in WHATS_NEW {
                lines.push(vec![("• ".into(), ACCENT), ((*item).into(), INK)]);
            }
        }
        Page::Topic(Topic::Docs) => {
            lines.push(vec![("Docs & tips".into(), INK)]);
            lines.push(vec![]);
            for tip in TIPS {
                lines.push(vec![("• ".into(), ACCENT), ((*tip).into(), INK)]);
            }
            lines.push(vec![]);
            lines.push(vec![
                ("prismattyc --help · pmux --help · ".into(), DIM),
                (REPO_URL.into(), LINK),
            ]);
        }
        Page::Topic(Topic::Changelog) => {
            lines.push(vec![("Changelog".into(), INK)]);
            lines.push(vec![]);
            lines.push(vec![
                (format!("{REPO_URL}/releases"), LINK),
                (" · ".into(), DIM),
                (format!("{REPO_URL}/blob/main/CHANGELOG.md"), LINK),
            ]);
        }
        Page::Topic(Topic::Walkthrough) => {
            lines.push(vec![("Walkthrough".into(), INK)]);
            lines.push(vec![]);
            lines.push(vec![(
                "Level 0 opens in the windowed host. The pane stays usable.".into(),
                INK,
            )]);
        }
    }
    if let Page::Topic(_) = page {
        lines.push(vec![]);
        lines.push(vec![("any key to go back".into(), DIM)]);
    }
    // The art rows carry a left margin for the top-left flare; indent every
    // other line by the same amount so text stays aligned with the first
    // letter (and topic pages match the main page).
    let art_rows = if page == Page::Main { ART.len() } else { 0 };
    let pad = " ".repeat(ART_MARGIN_LEFT);
    for line in lines.iter_mut().skip(art_rows) {
        if !line.is_empty() {
            line.insert(0, (pad.clone(), INK));
        }
    }
    lines
}

/// The wordmark in two rows of half blocks, for windows too narrow for [`ART`].
/// One blank column separates letters.
pub const COMPACT_ART: [&str; 2] = [
    "█▀█ █▀█ ▀█▀ █▀▀ █▄█ █▀█ ▀█▀ ▀█▀ █ █ █▀▀",
    "█▀▀ █▀▄ ▄█▄ ▄▄█ █ █ █▀█  █   █   █  █▄▄",
];

/// Columns of side padding the compact and one-line wordmarks keep.
const NARROW_SIDE_PAD_COLS: usize = 2;

/// How much of the wordmark a window can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fit {
    /// The animated block wordmark with its flare margins.
    Full,
    /// Two rows of half blocks, static.
    Compact,
    /// One line of text.
    Wordmark,
}

/// A page laid out for a window of known size.
#[derive(Debug, Clone)]
pub struct Fitted {
    pub fit: Fit,
    pub lines: Vec<Vec<Span>>,
    /// Leading lines that are wordmark art, painted as monospace cells.
    pub art_rows: usize,
    /// The line drawn as the page title.
    pub title_line: usize,
}

impl Fitted {
    /// True when the animated art, its flares and rays are on screen.
    #[must_use]
    pub fn animated_art(&self) -> bool {
        self.fit == Fit::Full
    }
}

fn cells(text: &str) -> usize {
    prismattyc_core::line_display_width(text)
}

fn line_cells(line: &[Span]) -> usize {
    line.iter().map(|(text, _)| cells(text)).sum()
}

/// Cut `text` to `max` columns, ending in an ellipsis when anything was cut.
fn ellipsize(text: &str, max: usize) -> String {
    if cells(text) <= max {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let w = prismattyc_core::char_display_width(ch);
        if used + w + 1 > max {
            break;
        }
        out.push(ch);
        used += w;
    }
    if max > 0 {
        out.push('…');
    }
    out
}

/// Fit a styled line to `max` columns, cutting the last spans first.
fn clip_line(line: Vec<Span>, max: usize) -> Vec<Span> {
    if line_cells(&line) <= max {
        return line;
    }
    let mut out = Vec::new();
    let mut used = 0;
    for (text, rgb) in line {
        let room = max.saturating_sub(used);
        if cells(&text) <= room {
            used += cells(&text);
            out.push((text, rgb));
            continue;
        }
        let cut = ellipsize(&text, room);
        if !cut.is_empty() {
            out.push((cut, rgb));
        }
        break;
    }
    out
}

/// Break `text` at spaces into lines of at most `max` columns.
fn wrap(text: &str, max: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split(' ') {
        let word = if cells(word) > max {
            ellipsize(word, max)
        } else {
            word.to_string()
        };
        if current.is_empty() {
            current = word;
        } else if cells(&current) + 1 + cells(&word) <= max {
            current.push(' ');
            current.push_str(&word);
        } else {
            lines.push(std::mem::replace(&mut current, word));
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// Rows the unconstrained main page needs.
fn full_rows() -> usize {
    layout(Page::Main, "0.0.0", 0, None).len()
}

/// Choose the wordmark a `cols` by `rows` window can show.
#[must_use]
pub fn fit_for(cols: usize, rows: usize) -> Fit {
    if cols >= art_frame_width() && rows >= full_rows() {
        return Fit::Full;
    }
    let compact_cols = COMPACT_ART[0].chars().count() + 2 * NARROW_SIDE_PAD_COLS;
    // Two art rows, a gap, the title, a gap, the four topics, a gap, the keys.
    if cols >= compact_cols && rows >= COMPACT_ART.len() + 10 {
        return Fit::Compact;
    }
    Fit::Wordmark
}

/// One line of a fitted page and whether it may be dropped for height.
struct Entry {
    line: Vec<Span>,
    /// Dropped first when the window is short; lower numbers go first.
    drop_rank: Option<u8>,
}

fn keep(line: Vec<Span>) -> Entry {
    Entry {
        line,
        drop_rank: None,
    }
}

fn droppable(line: Vec<Span>, rank: u8) -> Entry {
    Entry {
        line,
        drop_rank: Some(rank),
    }
}

/// Lay `page` out for a window of `width_px` by `height_px` pixels, from the
/// cell width and the line height the painter will use. A fractional display
/// scale makes both larger, so the same pixels hold fewer columns and rows.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn fit_to_window(
    page: Page,
    version: &str,
    tip: usize,
    elapsed_ms: Option<u64>,
    resume: bool,
    (width_px, height_px): (usize, usize),
    (cell_w, line_h): (usize, usize),
) -> Fitted {
    layout_fit(
        page,
        version,
        tip,
        elapsed_ms,
        resume,
        width_px / cell_w.max(1),
        height_px / line_h.max(1),
    )
}

/// Lay `page` out for a window of `cols` by `rows` cells: pick the wordmark
/// that fits, keep every line inside the width (wrapping topic bullets and
/// ellipsizing the rest), and drop the least useful lines when the height is
/// short. The keys line is dropped last.
#[must_use]
pub fn layout_fit(
    page: Page,
    version: &str,
    tip: usize,
    elapsed_ms: Option<u64>,
    resume: bool,
    cols: usize,
    rows: usize,
) -> Fitted {
    let fit = if page == Page::Main {
        fit_for(cols, rows)
    } else {
        Fit::Wordmark
    };
    if fit == Fit::Full {
        return Fitted {
            fit,
            art_rows: ART.len(),
            title_line: ART.len() + 1,
            lines: layout_with_resume(page, version, tip, elapsed_ms, resume),
        };
    }
    let pad = if cols > 2 * NARROW_SIDE_PAD_COLS + 8 {
        NARROW_SIDE_PAD_COLS
    } else {
        0
    };
    let room = cols.saturating_sub(2 * pad).max(1);
    let indent = |line: Vec<Span>| -> Vec<Span> {
        let mut line = clip_line(line, room);
        if !line.is_empty() && pad > 0 {
            line.insert(0, (" ".repeat(pad), INK));
        }
        line
    };

    let mut entries: Vec<Entry> = Vec::new();
    let mut art_rows = 0;
    let mut title_line = 0;
    match page {
        Page::Main => {
            if fit == Fit::Compact {
                for row in COMPACT_ART {
                    let lead = cols.saturating_sub(cells(row)) / 2;
                    entries.push(keep(vec![(" ".repeat(lead), INK), (row.to_string(), INK)]));
                }
                art_rows = COMPACT_ART.len();
                entries.push(droppable(vec![], 3));
            }
            title_line = entries.len();
            let mut title: Vec<Span> = vec![
                ("Prismattyc ".into(), INK),
                (format!("v{version}{}", git_suffix()), DIM),
            ];
            if line_cells(&title) + 5 + cells(TAGLINE) <= room {
                title.push(("  —  ".into(), DIM));
                title.push((TAGLINE.into(), INK));
            }
            entries.push(keep(indent(title)));
            entries.push(droppable(vec![], 2));
            let tip_text = TIPS[tip % TIPS.len()];
            for (index, text) in wrap(tip_text, room.saturating_sub(5)).iter().enumerate() {
                let lead = if index == 0 { "tip: " } else { "     " };
                entries.push(droppable(
                    indent(vec![(lead.into(), ACCENT), (text.clone(), DIM)]),
                    0,
                ));
            }
            entries.push(droppable(vec![], 0));
            let topic4 = if resume {
                "Resume walkthrough"
            } else {
                "Walkthrough"
            };
            // The last topic goes first, so 1 stays longest.
            for (rank, (key, label)) in [
                ("1.  ", format!("What's new in v{version}")),
                ("2.  ", "Docs & tips".to_string()),
                ("3.  ", "Changelog".to_string()),
                ("4.  ", topic4.to_string()),
            ]
            .into_iter()
            .enumerate()
            {
                entries.push(droppable(
                    indent(vec![(key.into(), ACCENT), (label, INK)]),
                    10 - rank as u8,
                ));
            }
            entries.push(droppable(vec![], 1));
            // The long form needs 28 columns; a very narrow window gets the short one.
            let start = if room >= 28 {
                "  Start session      "
            } else {
                "  Start  "
            };
            entries.push(keep(indent(vec![
                ("⏎".into(), ACCENT),
                (start.into(), INK),
                ("q".into(), ACCENT),
                ("  Quit".into(), INK),
            ])));
        }
        Page::Topic(topic) => {
            let body = layout_with_resume(Page::Topic(topic), version, tip, None, false);
            for line in body {
                let text: String = line.iter().map(|(text, _)| text.as_str()).collect();
                let text = text.trim_start();
                if let Some(item) = text.strip_prefix("• ") {
                    for (index, part) in wrap(item, room.saturating_sub(2)).into_iter().enumerate()
                    {
                        let lead = if index == 0 { "• " } else { "  " };
                        entries.push(keep(indent(vec![(lead.into(), ACCENT), (part, INK)])));
                    }
                } else {
                    let trimmed: Vec<Span> = line
                        .into_iter()
                        .enumerate()
                        .map(|(index, (text, rgb))| {
                            (
                                if index == 0 {
                                    text.trim_start().to_string()
                                } else {
                                    text
                                },
                                rgb,
                            )
                        })
                        .filter(|(text, _)| !text.is_empty())
                        .collect();
                    entries.push(keep(indent(trimmed)));
                }
            }
        }
    }
    // Short window: remove the lowest ranks first until the page fits.
    while entries.len() > rows {
        let Some(victim) = entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| entry.drop_rank.map(|rank| (rank, index)))
            .min_by_key(|(rank, index)| (*rank, std::cmp::Reverse(*index)))
            .map(|(_, index)| index)
        else {
            break;
        };
        entries.remove(victim);
        if victim < title_line {
            title_line -= 1;
        }
    }
    entries.truncate(rows.max(1));
    Fitted {
        fit,
        art_rows,
        title_line,
        lines: entries.into_iter().map(|entry| entry.line).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remapped_splash_keys_act_and_the_old_keys_do_not() {
        use crate::keybind::{action_in, keymap_from_contexts, Context};
        let keymap =
            keymap_from_contexts("[key_contexts.splash]\ndismiss = \"space\"\ntopic_2 = \"d\"\n");
        let none = ModifiersState::empty();
        let on_main =
            |key: Key| action_for(Page::Main, action_in(&keymap, Context::Splash, &key, none));
        assert_eq!(on_main(Key::Named(NamedKey::Space)), Some(Action::Dismiss));
        assert_eq!(on_main(Key::Named(NamedKey::Enter)), None);
        assert_eq!(
            on_main(Key::Character("d".into())),
            Some(Action::Show(Topic::Docs))
        );
        assert_eq!(on_main(Key::Character("2".into())), None);
    }
    use prismattyc_core::splash::{FLARE_GLYPH, FLARE_PEAK_GLYPH, SETTLED_MS, SPECTRUM};

    fn char_key(s: &str) -> Key {
        Key::Character(s.into())
    }

    #[test]
    fn main_page_keymap_matches_cli() {
        let no_mods = ModifiersState::empty();
        assert_eq!(
            key_action(Page::Main, &Key::Named(NamedKey::Enter), no_mods),
            Some(Action::Dismiss)
        );
        assert_eq!(
            key_action(Page::Main, &Key::Named(NamedKey::Escape), no_mods),
            Some(Action::Dismiss)
        );
        assert_eq!(
            key_action(Page::Main, &char_key("q"), no_mods),
            Some(Action::Quit)
        );
        assert_eq!(
            key_action(Page::Main, &char_key("1"), no_mods),
            Some(Action::Show(Topic::WhatsNew))
        );
        assert_eq!(
            key_action(Page::Main, &char_key("2"), no_mods),
            Some(Action::Show(Topic::Docs))
        );
        assert_eq!(
            key_action(Page::Main, &char_key("3"), no_mods),
            Some(Action::Show(Topic::Changelog))
        );
        assert_eq!(
            key_action(Page::Main, &char_key("4"), no_mods),
            Some(Action::Show(Topic::Walkthrough))
        );
        assert_eq!(key_action(Page::Main, &char_key("x"), no_mods), None);
    }

    #[test]
    fn ctrl_c_and_ctrl_d_quit() {
        let ctrl = ModifiersState::CONTROL;
        for key in ["c", "d"] {
            assert_eq!(
                key_action(Page::Main, &char_key(key), ctrl),
                Some(Action::Quit)
            );
            assert_eq!(
                key_action(Page::Topic(Topic::Docs), &char_key(key), ctrl),
                Some(Action::Quit)
            );
        }
        // Plain c/d are not quit.
        assert_eq!(
            key_action(Page::Main, &char_key("c"), ModifiersState::empty()),
            None
        );
    }

    #[test]
    fn topic_page_any_key_backs_out_and_q_quits() {
        let no_mods = ModifiersState::empty();
        let page = Page::Topic(Topic::WhatsNew);
        assert_eq!(
            key_action(page, &char_key("x"), no_mods),
            Some(Action::Back)
        );
        assert_eq!(
            key_action(page, &Key::Named(NamedKey::Enter), no_mods),
            Some(Action::Back)
        );
        assert_eq!(
            key_action(page, &char_key("q"), no_mods),
            Some(Action::Quit)
        );
    }

    #[test]
    fn suppression_matches_cli_env_and_config() {
        // Default: show on a bare launch.
        assert!(should_show(false, false, false, true));
        // CLI `--no-splash` hides even when config splash is on.
        assert!(!should_show(true, false, false, true));
        // An explicit PROGRAM skips the splash. Running sessions are not a gate.
        assert!(!should_show(false, true, false, true));
        // `PRISMATTYC_NO_SPLASH` hides even when config splash is on.
        assert!(!should_show(false, false, true, true));
        // Config `splash = false` hides when CLI and env do not suppress.
        assert!(!should_show(false, false, false, false));
        // Config on does not override CLI or env suppressors.
        assert!(!should_show(true, false, false, true));
        assert!(!should_show(false, false, true, true));
    }

    #[test]
    fn first_window_shows_the_splash() {
        assert!(show_on_launch(
            true, false, false, false, false, false, true
        ));
    }

    #[test]
    fn later_windows_editor_update_program_and_opt_outs_skip_the_splash() {
        assert!(!show_on_launch(
            false, false, false, false, false, false, true
        ));
        assert!(!show_on_launch(
            true, true, false, false, false, false, true
        ));
        assert!(!show_on_launch(
            true, false, true, false, false, false, true
        ));
        assert!(!show_on_launch(
            true, false, false, true, false, false, true
        ));
        assert!(!show_on_launch(
            true, false, false, false, true, false, true
        ));
        assert!(!show_on_launch(
            true, false, false, false, false, true, true
        ));
        assert!(!show_on_launch(
            true, false, false, false, false, false, false
        ));
    }

    #[test]
    fn main_layout_has_art_version_tip_and_menu() {
        let lines = layout(Page::Main, "1.2.3", 0, Some(SETTLED_MS));
        let text: String = lines
            .iter()
            .flat_map(|line| line.iter().map(|(t, _)| t.as_str()))
            .collect();
        assert!(text.contains("██████╗"));
        assert!(text.contains("v1.2.3"));
        assert!(
            text.contains(&format!("v1.2.3{}", prismattyc_core::git_suffix())),
            "header must include git stamp when baked: {text:?}"
        );
        assert!(text.contains(TIPS[0]));
        assert!(text.contains("What's new in v1.2.3"));
        assert!(text.contains("Docs & tips"));
        assert!(text.contains("Changelog"));
        assert!(text.contains("Walkthrough"));
        assert!(!text.contains("Resume walkthrough"));
        let resume = layout_with_resume(Page::Main, "1.2.3", 0, Some(SETTLED_MS), true);
        let resume_text: String = resume
            .iter()
            .flat_map(|line| line.iter().map(|(t, _)| t.as_str()))
            .collect();
        assert!(resume_text.contains("Resume walkthrough"));
        assert!(text.contains("Start session"));
        assert!(text.contains("Quit"));
        // Art spans carry the brand palette: ink fill, spectrum outlines.
        let art = &lines[0];
        assert!(art.iter().any(|(t, rgb)| t == "█" && *rgb == INK));
        for swatch in SPECTRUM {
            assert!(
                lines[..ART.len()]
                    .iter()
                    .flatten()
                    .any(|(_, rgb)| rgb == swatch),
                "missing spectrum color {swatch:?}"
            );
        }
    }

    #[test]
    fn art_animates_with_time() {
        // Frame 0 is dark; the settled frame shows the flare on the top row.
        let dark = layout(Page::Main, "1.0", 0, Some(0));
        assert!(dark[..ART.len()].iter().flatten().all(|(t, _)| t == " "));
        let settled = layout(Page::Main, "1.0", 0, Some(SETTLED_MS));
        assert!(settled[0]
            .iter()
            .any(|(t, _)| { t == &FLARE_GLYPH.to_string() || t == &FLARE_PEAK_GLYPH.to_string() }));
    }

    #[test]
    fn text_lines_align_with_the_first_letter() {
        let lines = layout(Page::Main, "1.0", 0, Some(SETTLED_MS));
        let pad = " ".repeat(ART_MARGIN_LEFT);
        for line in &lines[ART.len()..] {
            if !line.is_empty() {
                assert_eq!(line[0].0, pad);
            }
        }
        let topic = layout(Page::Topic(Topic::Docs), "1.0", 0, None);
        assert_eq!(topic[0][0].0, pad);
    }

    #[test]
    fn splash_window_fits_the_art_frame() {
        let (cols, rows) = window_cells(80, 24);
        assert!(cols >= art_frame_width() + 2 * WINDOW_SIDE_PAD_COLS);
        assert!(rows >= 24);
        // A larger base wins.
        assert_eq!(window_cells(300, 90), (300, 90));
    }

    #[test]
    fn static_splash_never_ticks_and_lays_out_plain_art() {
        let mut splash = Splash::new(false);
        assert!(!splash.tick());
        assert!(splash.next_frame_at().is_none());
        assert!(splash.frame_clock().is_none());
        let lines = layout(Page::Main, "1.0", 0, splash.frame_clock());
        let text: String = lines[0].iter().map(|(t, _)| t.as_str()).collect();
        assert!(text.contains("██████╗"));
        assert!(!text.contains(FLARE_GLYPH) && !text.contains(FLARE_PEAK_GLYPH));
        // Same width as an animated frame, so text below stays aligned.
        assert_eq!(
            lines[0].len(),
            layout(Page::Main, "1.0", 0, Some(0))[0].len()
        );
        // An animated splash reports a clock on the main page only.
        let mut live = Splash::new(true);
        assert!(live.frame_clock().is_some());
        live.page = Page::Topic(Topic::Docs);
        assert!(live.frame_clock().is_none());
    }

    #[test]
    fn a_stale_tick_leaves_the_next_frame_already_due() {
        let mut splash = Splash::new(true);
        splash.shown_at = Instant::now() - Duration::from_millis(400);
        splash.last_slot = 0;
        let next = splash.next_frame_at().expect("main page animates");
        assert!(
            next <= Instant::now(),
            "a late first paint must still wake, not sit in Wait"
        );
    }

    #[test]
    fn deadlines_are_absolute_slots_of_the_period() {
        let mut splash = Splash::new(true);
        for slot in [0u64, 1, 7, 600] {
            splash.last_slot = slot;
            assert_eq!(
                splash.next_frame_at(),
                Some(splash.shown_at + Duration::from_micros(slot_start_us(slot + 1))),
            );
        }
        // One period is about 16.7 ms, in holds as in sweeps.
        splash.last_slot = 0;
        let first = splash.next_frame_at().unwrap() - splash.shown_at;
        assert_eq!(first, Duration::from_micros(16_667));
    }

    #[test]
    fn a_late_tick_does_not_shift_later_deadlines() {
        let mut splash = Splash::new(true);
        // The wake is 9 ms late for slot 3 (due at 50.0 ms, woken at ~59 ms).
        splash.shown_at = Instant::now() - Duration::from_millis(59);
        splash.last_slot = 2;
        let before = splash.shown_at + Duration::from_micros(slot_start_us(4));
        assert!(splash.tick(), "slot 3 is due");
        assert_eq!(splash.last_slot, 3);
        // The next deadline stays on the grid: slot 4, not wake time + period.
        assert_eq!(splash.next_frame_at(), Some(before));
    }

    #[test]
    fn missed_slots_are_skipped_not_replayed() {
        let mut splash = Splash::new(true);
        splash.shown_at = Instant::now() - Duration::from_millis(500);
        splash.last_slot = 2;
        assert!(splash.tick(), "one repaint for the whole stall");
        let landed = splash.last_slot;
        assert!(landed >= frame_slot(500_000), "jumps to the current slot");
        assert!(landed > 3, "slots 3..landed are skipped");
        assert!(!splash.tick(), "no catch-up burst");
        assert!(splash.next_frame_at().unwrap() > Instant::now());
    }

    #[test]
    fn tick_quantizes_frames_and_only_on_main_page() {
        let mut splash = Splash::new(true);
        splash.last_slot = 0;
        // Immediately after a tick nothing is due; the deadline is one
        // frame out.
        assert!(!splash.tick());
        let next = splash.next_frame_at().expect("main page animates");
        assert!(next > splash.shown_at);
        assert!(next <= splash.shown_at + Duration::from_micros(slot_start_us(1)));
        splash.page = Page::Topic(Topic::Docs);
        assert!(!splash.tick());
        assert!(splash.next_frame_at().is_none());
    }

    #[test]
    fn no_deadline_when_the_animation_is_off() {
        let mut off = Splash::new(false);
        off.last_slot = 5;
        assert!(off.next_frame_at().is_none());
        off.shown_at = Instant::now() - Duration::from_secs(5);
        assert!(!off.tick());
        assert_eq!(off.last_slot, 5, "a static splash never advances");
    }

    #[test]
    fn frame_clock_is_elapsed_time_not_a_frame_count() {
        let mut splash = Splash::new(true);
        splash.shown_at = Instant::now() - Duration::from_millis(1_234);
        let clock = splash.frame_clock().expect("animated main page");
        assert!((1_234..1_240).contains(&clock), "{clock}");
        // A stalled paint does not slow the art: position follows the clock.
        splash.last_slot = 3;
        let later = splash.frame_clock().unwrap();
        assert!(later >= clock);
    }

    #[test]
    fn topic_layouts_render_content() {
        let whats_new = layout(Page::Topic(Topic::WhatsNew), "9.9", 0, None);
        let text: String = whats_new
            .iter()
            .flat_map(|line| line.iter().map(|(t, _)| t.as_str()))
            .collect();
        assert!(text.contains("What's new in v9.9"));
        assert!(text.contains("any key to go back"));

        let docs = layout(Page::Topic(Topic::Docs), "9.9", 0, None);
        let text: String = docs
            .iter()
            .flat_map(|line| line.iter().map(|(t, _)| t.as_str()))
            .collect();
        assert!(text.contains(REPO_URL));
        // URLs are link-blue, not dim.
        assert!(
            docs.iter()
                .flatten()
                .any(|(t, rgb)| t.contains(REPO_URL) && *rgb == LINK),
            "repo URL not link-colored"
        );

        let changelog = layout(Page::Topic(Topic::Changelog), "9.9", 0, None);
        let text: String = changelog
            .iter()
            .flat_map(|line| line.iter().map(|(t, _)| t.as_str()))
            .collect();
        assert!(text.contains("releases"));
    }

    fn plain(line: &[Span]) -> String {
        line.iter().map(|(text, _)| text.as_str()).collect()
    }

    fn page_text(fitted: &Fitted) -> String {
        fitted
            .lines
            .iter()
            .map(|line| plain(line))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn the_wordmark_shrinks_with_the_window() {
        let wide = art_frame_width();
        let tall = full_rows();
        assert_eq!(fit_for(wide, tall), Fit::Full);
        assert_eq!(fit_for(wide - 1, tall), Fit::Compact);
        assert_eq!(fit_for(wide, tall - 1), Fit::Compact);
        assert_eq!(fit_for(60, 30), Fit::Compact);
        assert_eq!(fit_for(30, 30), Fit::Wordmark);
        assert_eq!(fit_for(160, 8), Fit::Wordmark);
    }

    #[test]
    fn a_roomy_window_keeps_the_animated_art_untouched() {
        let fitted = layout_fit(Page::Main, "0.3.62", 0, Some(0), false, 160, 40);
        let plain_layout = layout_with_resume(Page::Main, "0.3.62", 0, Some(0), false);
        assert_eq!(fitted.fit, Fit::Full);
        assert_eq!(fitted.art_rows, ART.len());
        assert_eq!(fitted.lines, plain_layout);
    }

    #[test]
    fn no_line_is_wider_than_the_window_or_taller_than_it_allows() {
        let pages = [
            Page::Main,
            Page::Topic(Topic::WhatsNew),
            Page::Topic(Topic::Docs),
            Page::Topic(Topic::Changelog),
            Page::Topic(Topic::Walkthrough),
        ];
        for page in pages {
            for cols in 12..=130 {
                for rows in [3, 6, 9, 12, 16, 24, 40] {
                    let fitted = layout_fit(page, "0.3.62", 3, None, false, cols, rows);
                    assert!(
                        fitted.lines.len() <= rows,
                        "{page:?} {cols}x{rows}: {} lines",
                        fitted.lines.len()
                    );
                    for line in &fitted.lines {
                        assert!(
                            line_cells(line) <= cols,
                            "{page:?} {cols}x{rows}: {:?} is {} columns",
                            plain(line),
                            line_cells(line)
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_short_window_keeps_the_keys_and_loses_the_tip_first() {
        let tall = layout_fit(Page::Main, "0.3.62", 0, None, false, 70, 20);
        assert!(page_text(&tall).contains("tip:"));
        let short = layout_fit(Page::Main, "0.3.62", 0, None, false, 70, 7);
        let text = page_text(&short);
        assert!(!text.contains("tip:"), "{text}");
        assert!(
            text.contains("Start session") && text.contains("Quit"),
            "{text}"
        );
        assert!(text.contains("What's new"), "{text}");
        let tiny = layout_fit(Page::Main, "0.3.62", 0, None, false, 70, 4);
        let text = page_text(&tiny);
        assert!(
            text.contains("Quit"),
            "the keys line is dropped last: {text}"
        );
        assert!(text.contains("Prismattyc"), "{text}");
    }

    #[test]
    fn a_narrow_window_still_names_the_product_and_the_keys() {
        for cols in 16..=40 {
            let fitted = layout_fit(Page::Main, "0.3.62", 0, None, false, cols, 20);
            let text = page_text(&fitted);
            assert!(text.contains("Prismattyc"), "{cols}: {text}");
            assert!(text.contains('q'), "{cols}: {text}");
            assert_eq!(fitted.fit, Fit::Wordmark, "{cols}");
            assert_eq!(fitted.art_rows, 0);
            assert!(plain(&fitted.lines[fitted.title_line]).contains("Prismattyc"));
        }
    }

    #[test]
    fn the_compact_logo_is_centered_and_marks_its_rows_as_art() {
        let fitted = layout_fit(Page::Main, "0.3.62", 0, None, false, 70, 24);
        assert_eq!(fitted.fit, Fit::Compact);
        assert_eq!(fitted.art_rows, COMPACT_ART.len());
        let logo = plain(&fitted.lines[0]);
        let lead = logo.chars().take_while(|c| *c == ' ').count();
        let trail = 70 - lead - cells(COMPACT_ART[0]);
        assert!(lead.abs_diff(trail) <= 1, "lead {lead}, trail {trail}");
        assert!(!fitted.animated_art());
        assert_eq!(
            plain(&fitted.lines[fitted.title_line])
                .trim_start()
                .chars()
                .next(),
            Some('P')
        );
    }

    #[test]
    fn topic_bullets_wrap_instead_of_running_off_the_window() {
        let fitted = layout_fit(Page::Topic(Topic::Docs), "0.3.62", 0, None, false, 40, 60);
        let text = page_text(&fitted);
        let longest = TIPS.iter().map(|tip| cells(tip)).max().unwrap();
        assert!(
            longest > 40,
            "the fixture needs a tip longer than the window"
        );
        for tip in TIPS {
            let last = tip.split(' ').next_back().unwrap();
            assert!(text.contains(last), "'{last}' was cut from: {text}");
        }
    }

    #[test]
    fn compact_logo_rows_have_one_width_and_a_letter_per_column_group() {
        assert_eq!(cells(COMPACT_ART[0]), cells(COMPACT_ART[1]));
        // Ten letters of three columns with a gap between each.
        assert_eq!(cells(COMPACT_ART[0]), 10 * 3 + 9);
    }
}
