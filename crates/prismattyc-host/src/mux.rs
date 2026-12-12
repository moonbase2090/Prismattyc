//! Multi-pane runtime binding for the windowed host.
#[path = "mux_local.rs"]
mod local;
pub(crate) use local::Recipe as LocalRecipe;

#[cfg(all(test, native_transport))]
#[path = "mux_native_tests.rs"]
mod native_tests;

use crate::space_rail::RailSide;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use portable_pty::PtySize;
use prismattyc_core::{Cursor, GridDamage, Selection};
use prismattyc_emulator::{ColorQueryPalette, CursorShape, Emulator, PlacedImage, PtySession};
use prismattyc_mux::{
    apply_arrangement, even_horizontal_row, even_two_row_grid, even_vertical_column,
    layout_to_rects, rects_with_float, Arrangement, Axis, CellRect, ClientView, Domain, PaneId,
    PaneLayout, SavedFloat, SavedFloats, SessionId, SizeOwner, WindowId, DEFAULT_MIN_COLS,
    DEFAULT_MIN_ROWS,
};
use prismattyc_protocol::ViewerId;

use crate::attach_log::{self, LogMessage};
pub(crate) use crate::capability::Experimental;
#[cfg(native_transport)]
use crate::capability::QueryReply;
use crate::capability::{self, CapabilityGrant, ChildWrite};

const FROM_PTY_CAP: usize = 64;
const TO_CHILD_CAP: usize = 32;
const MAX_PTY_DRAIN_PER_PANE: usize = 8;
/// Wakes the winit loop when a pane reader has bytes (or the child exits).
/// Optional so mux unit tests can spawn without an event loop.
pub(crate) type Wake = Arc<dyn Fn() + Send + Sync>;

fn next_runtime_instance() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// How long after its last visible output a pane still counts as "active".
pub(crate) const ACTIVE_WINDOW: Duration = Duration::from_millis(1500);
/// Quiet gap before an unfocused pane's next output (or silence) badges.
pub(crate) const QUIET_GAP: Duration = Duration::from_secs(3);
/// Cursor-visibility flips closer than this latch a 500ms caret blink
/// instead of scheduling a redraw per flip. Matches the host blink period.
pub(crate) const VISIBILITY_STORM_MS: u128 = 500;

/// Visibility-only DECTCEM flips. A burst faster than [`VISIBILITY_STORM_MS`]
/// latches so the host timer owns the caret.
#[derive(Debug, Clone, Copy)]
struct VisibilityStorm {
    last_flip: Option<Instant>,
    latched: bool,
}

impl VisibilityStorm {
    fn new() -> Self {
        Self {
            last_flip: None,
            latched: false,
        }
    }

    /// Record a visibility-only flip. Returns whether this flip should redraw.
    fn note_flip(&mut self, now: Instant) -> bool {
        let rapid = self
            .last_flip
            .is_some_and(|at| now.saturating_duration_since(at).as_millis() < VISIBILITY_STORM_MS);
        self.last_flip = Some(now);
        if rapid {
            self.latched = true;
            false
        } else {
            self.latched = false;
            true
        }
    }

    fn quiet(&self, now: Instant) -> bool {
        self.latched
            && self.last_flip.is_some_and(|at| {
                now.saturating_duration_since(at).as_millis() >= VISIBILITY_STORM_MS
            })
    }
}

/// Bytes need a redraw when something visible changed. A visibility-only
/// flip inside the storm window does not.
fn chunk_needs_redraw(
    structural: bool,
    visibility_changed: bool,
    storm: &mut VisibilityStorm,
    now: Instant,
) -> bool {
    if structural {
        true
    } else if visibility_changed {
        storm.note_flip(now)
    } else {
        false
    }
}

struct LogCellSnapshot {
    cell: prismattyc_core::Cell,
    combining: Vec<char>,
    hyperlink: Option<Arc<str>>,
}

fn snapshot_log_row(
    screen: &prismattyc_core::Screen,
    row: usize,
    hyperlinks: &mut HashSet<Arc<str>>,
) -> Vec<LogCellSnapshot> {
    screen
        .view_row(row)
        .expect("snapshot row belongs to screen")
        .enumerate()
        .map(|(col, cell)| LogCellSnapshot {
            cell: *cell,
            combining: cell.combining_marks().to_vec(),
            hyperlink: screen.hyperlink_uri_at_view(0, row, col).map(|uri| {
                if let Some(shared) = hyperlinks.get(uri) {
                    return Arc::clone(shared);
                }
                let shared: Arc<str> = Arc::from(uri);
                hyperlinks.insert(Arc::clone(&shared));
                shared
            }),
        })
        .collect()
}

struct ChunkSnapshot {
    damage: GridDamage,
    cursor: Cursor,
    shape: CursorShape,
    visible: bool,
    blink: bool,
    history: usize,
    scrolled: u64,
    images: u64,
}

fn image_stamp(images: &[PlacedImage]) -> u64 {
    let mut stamp = images.len() as u64;
    for image in images {
        stamp = stamp
            .wrapping_mul(0x9E37_79B1_85EB_CA87)
            .wrapping_add(u64::from(image.id));
        stamp = stamp
            .wrapping_mul(0x9E37_79B1_85EB_CA87)
            .wrapping_add(u64::from(image.placement_id));
        stamp = stamp
            .wrapping_mul(0x9E37_79B1_85EB_CA87)
            .wrapping_add(image.anchor_abs_line);
        stamp = stamp
            .wrapping_mul(0x9E37_79B1_85EB_CA87)
            .wrapping_add(u64::from(image.anchor_col));
        stamp = stamp
            .wrapping_mul(0x9E37_79B1_85EB_CA87)
            .wrapping_add(u64::from(image.width));
        stamp = stamp
            .wrapping_mul(0x9E37_79B1_85EB_CA87)
            .wrapping_add(u64::from(image.height));
        let pixels = Arc::as_ptr(&image.rgba) as *const u8;
        stamp = stamp
            .wrapping_mul(0x9E37_79B1_85EB_CA87)
            .wrapping_add(pixels as usize as u64);
    }
    stamp
}

/// Attention-based unseen badge. Focused panes never badge.
fn apply_unseen_v2(
    unseen: &mut bool,
    last_output_at: &mut Option<Instant>,
    finish_watch: &mut bool,
    now: Instant,
    focused: bool,
    content_changed: bool,
    bell: bool,
) {
    if focused {
        *unseen = false;
        *finish_watch = false;
        if content_changed {
            *last_output_at = Some(now);
        }
        return;
    }
    if bell {
        *unseen = true;
    }
    if content_changed {
        let quiet = last_output_at.is_none_or(|at| now.saturating_duration_since(at) >= QUIET_GAP);
        if quiet {
            *unseen = true;
        }
        *last_output_at = Some(now);
        return;
    }
    if *finish_watch
        && last_output_at.is_some_and(|at| now.saturating_duration_since(at) >= QUIET_GAP)
    {
        *unseen = true;
        *finish_watch = false;
    }
}
const MAX_SCROLLBACK: usize = 10_000;

/// Pixel geometry shared by paint, hit-testing, and PTY sizing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HostGeom {
    pub cell_w: usize,
    pub cell_h: usize,
    /// Window edge to pane slot/chrome.
    pub window_pad: usize,
    /// Inter-pane gap. This is zero for a single-pane layout.
    pub pane_gap: usize,
    /// Inter-tab gap. Configured `pane_gap_px` even when `pane_gap` is 0
    /// (single-pane active tab). Rail paint and hit-test use this only.
    pub rail_gap: usize,
    /// Pane slot/chrome to terminal cells and tab content.
    pub inner_pad: usize,
    /// Reserved top strip when `tab_count > 1`. Zero on the single-tab path.
    pub top_chrome_px: usize,
    /// Pane arrangement header below the tab strip.
    pub pane_header_px: usize,
    /// Right gutter reserved for the host scrollbar. Subtracted from
    /// the content box before PTY cols. Zero when `inner_pad` already fits
    /// `SCROLLBAR_GUTTER_PX` (the bar sits in the right padding).
    pub scrollbar_gutter_px: usize,
    /// Horizontal shift applied to every pane origin so the pixels the cell
    /// grid cannot fill are split between both edges instead of piling on the
    /// right. Set by `refit_geom`; zero until the window size is known.
    pub slack_x: usize,
    /// Vertical counterpart of [`Self::slack_x`].
    pub slack_y: usize,
    /// Spaces rail edge. `Off` reserves nothing.
    pub rail_side: RailSide,
    /// Reserved thickness of the spaces rail: a row height on the bottom or
    /// top edge, `rail_chip_cols` cells on the left or right edge.
    pub rail_px: usize,
    /// Reserved width of a left-docked sidebar (issue #113). Graphite and
    /// classic both honor `layout = "sidebar"`. A right dock stores the
    /// width in `rail_px` instead, and the rail it replaces is 0.
    pub sidebar_px: usize,
    /// Fixed chip width of the spaces rail in cells.
    pub rail_chip_cols: usize,
    /// Graphite chrome sizing (#104). [`ChromeGeom::CLASSIC`] adds nothing.
    pub chrome: ChromeGeom,
}

/// Graphite chrome geometry (#104). Classic leaves every field at its
/// [`ChromeGeom::CLASSIC`] value, so classic layout and hit-testing are
/// byte-for-byte what they were before the setting existed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ChromeGeom {
    /// `chrome_style = "graphite"`.
    pub graphite: bool,
    /// Window scale factor × 1000; Graphite design pixels scale by it.
    pub scale_milli: u32,
}

impl ChromeGeom {
    pub(crate) const CLASSIC: Self = Self {
        graphite: false,
        scale_milli: 1000,
    };

    /// Physical pixels for a Graphite design size at this window scale.
    pub(crate) fn px(self, design: f32) -> usize {
        (design * self.scale_milli as f32 / 1000.0).round().max(0.0) as usize
    }

    /// Graphite pane title row, inside the top of every pane slot. Zero in
    /// classic.
    pub(crate) fn pane_header(self) -> usize {
        if self.graphite {
            self.px(crate::graphite::PANE_HEADER_H)
        } else {
            0
        }
    }
}

/// Overlay width of the host scrollback scrollbar (matches raster).
pub(crate) const SCROLLBAR_GUTTER_PX: usize = 8;

/// Extra content-box pixels for the bar when right padding cannot hold it.
///
/// `pane_gap` sits between slots (half on each side), so it does not host
/// the bar at the slot's right edge. Only `inner_pad >= SCROLLBAR_GUTTER_PX`
/// keeps PTY columns unchanged.
pub(crate) fn scrollbar_gutter_for(inner_pad: usize) -> usize {
    if inner_pad >= SCROLLBAR_GUTTER_PX {
        0
    } else {
        SCROLLBAR_GUTTER_PX
    }
}

/// Palette / `[keys]` retile of the current tab's existing panes.
/// None of these spawn or close a pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LayoutPreset {
    Single,
    SplitH,
    SplitV,
    Grid,
    MainVertical,
    MainHorizontal,
}

/// Outcome of [`MuxRuntime::apply_preset`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PresetOutcome {
    Applied,
    /// Layout was left unchanged; show the string as a status message.
    Unchanged(&'static str),
}

/// Arrange target for the tabs-bar Arrange buttons (issue #107): one pane,
/// a side-by-side split, or a 2×2 grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ArrangeTarget {
    Single,
    Split,
    Grid,
}

impl ArrangeTarget {
    /// Position in the sidebar's Arrange control (`graphite::SIDEBAR_ARRANGE`).
    pub(crate) fn button(self) -> usize {
        match self {
            ArrangeTarget::Single => 0,
            ArrangeTarget::Split => 1,
            ArrangeTarget::Grid => 2,
        }
    }

    /// Pane slots the target holds.
    pub(crate) fn capacity(self) -> usize {
        match self {
            ArrangeTarget::Single => 1,
            ArrangeTarget::Split => 2,
            ArrangeTarget::Grid => 4,
        }
    }
}

/// Outcome of [`MuxRuntime::arrange`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ArrangeOutcome {
    /// Retiled (and grew) to the target; `spawned` empty shells were added.
    Applied { spawned: usize },
    /// Shrinking never closes panes: the focused pane zoomed while `hidden`
    /// siblings keep running.
    Zoomed { total: usize, hidden: usize },
    /// Already in the target state (single pane, or zoomed on the focus).
    Unchanged,
}

/// Attach pane after its child exited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Placeholder {
    pub reason: String,
    pub gone: bool,
}

/// Result of `MuxRuntime::detach_view`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DetachView {
    /// Another tab remains; this view is gone.
    ClosedTab,
    /// Last tab. Caller must exit the host window.
    ExitHost,
}

/// Compact per-tab strip model for the windowed host (tab controls).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TabInfo {
    pub window: Option<WindowId>,
    pub title: String,
    /// User-selected host-tab label. `None` keeps follow-focus behavior.
    pub fixed_name: Option<String>,
    pub selected: bool,
    pub unseen: bool,
    pub active: bool,
    pub attention: bool,
    /// The client-local zoom hides this tab's other panes.
    pub zoomed: bool,
    /// Pane handles ([`pane_handle_w`] wide) at the left of the chip when the tab has
    /// more than one pane. Zero means the chip is the only handle.
    pub handles: usize,
    /// Handle index for the focused pane, when this tab has pane handles.
    pub focused_handle: Option<usize>,
    /// Hover label per handle: the pane title, else the
    /// attach name, else the attach session, else `pane N`. Same length as
    /// `handles`.
    pub handle_titles: Vec<String>,
    /// Per-handle live output (`is_active()`). Same length as `handles`.
    pub handle_active: Vec<bool>,
    /// Focused pane OSC title when set. Single-pane tabs
    /// always carry it; selected multi-pane tabs carry the focused pane.
    pub pane_title: Option<String>,
    pub git_label: Option<String>,
}

/// Normalise an OSC 0/2 title into a pane title. pmux-attach sends
/// `pmux: NAME` when nothing is set and appends ` — N mail` while letters
/// wait; both are chrome, not a title.
/// Whether an OSC title replaces the pane's current title: never while the
/// user's rename is pinned, else only when it differs.
pub(crate) fn accept_osc_title(
    pinned: bool,
    current: &Option<String>,
    incoming: &Option<String>,
) -> bool {
    !pinned && incoming != current
}

pub(crate) fn pane_title_from_osc(text: &str) -> Option<String> {
    let mut text = text.trim();
    if let Some(idx) = text.rfind(" — ") {
        let tail = &text[idx + " — ".len()..];
        if let Some(count) = tail.strip_suffix(" mail") {
            if count.parse::<u32>().is_ok() {
                text = text[..idx].trim_end();
            }
        }
    }
    if text.is_empty() || text == "pmux-attach" || text.starts_with("pmux: ") {
        return None;
    }
    Some(text.to_string())
}

/// The pane a same-tab pane drag reorders with when it ends on another
/// pane's handle in that tab. Drops onto other tabs, the empty end, or the
/// dragged pane's own handle are not swaps.
pub(crate) fn pane_drop_swap_target(
    from_tab: usize,
    pane: PaneId,
    hit: Option<StripHit>,
) -> Option<PaneId> {
    match hit {
        Some(StripHit::Pane {
            tab, pane: target, ..
        }) if tab == from_tab && target != pane => Some(target),
        _ => None,
    }
}

/// Hit in the tab strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StripHit {
    /// Tab chip body, or its close glyph.
    Tab { index: usize, close: bool },
    /// One-cell handle for a pane in a multi-pane tab.
    Pane {
        tab: usize,
        pane: PaneId,
        handle: usize,
    },
    /// Trailing empty drop target (new tab / move tab to end).
    EmptyEnd,
    /// Graphite: the Space dropdown at the bar's left edge.
    SpaceMenu,
    /// Graphite: the `+` button after the last tab.
    NewTab,
    /// Graphite: the `Run a command` field.
    Command,
    /// Graphite: the Settings gear button beside `Run a command`.
    Settings,
}

/// One draggable gap between the two halves of a split.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Divider {
    /// Path from the window's root: `false` = first child, `true` = second.
    pub path: Vec<bool>,
    pub axis: Axis,
    /// Bounding cells of the whole split node.
    pub bounds: CellRect,
    /// First cell column (Horizontal) or row (Vertical) of the second half.
    pub boundary: usize,
}

impl HostGeom {
    /// Pixel band of a divider: the gap between the two slots, widened by
    /// `slop` on each side so a zero-gap layout is still grabbable.
    /// Returns `(x, y, w, h)`.
    pub(crate) fn divider_px(self, divider: &Divider, slop: usize) -> (usize, usize, usize, usize) {
        let (bx, by, bw, bh) = self.pane_slot_px(divider.bounds);
        match divider.axis {
            Axis::Horizontal => {
                let second = CellRect {
                    col: divider.boundary,
                    row: divider.bounds.row,
                    cols: 1,
                    rows: 1,
                };
                let (sx, _, _, _) = self.pane_slot_px(second);
                // The first slot ends `pane_gap` before the second begins.
                let gap_start = sx.saturating_sub(self.pane_gap);
                (
                    gap_start.saturating_sub(slop),
                    by,
                    self.pane_gap.saturating_add(slop.saturating_mul(2)),
                    bh,
                )
            }
            Axis::Vertical => {
                let second = CellRect {
                    col: divider.bounds.col,
                    row: divider.boundary,
                    cols: 1,
                    rows: 1,
                };
                let (_, sy, _, _) = self.pane_slot_px(second);
                let gap_start = sy.saturating_sub(self.pane_gap);
                (
                    bx,
                    gap_start.saturating_sub(slop),
                    bw,
                    self.pane_gap.saturating_add(slop.saturating_mul(2)),
                )
            }
        }
    }

    /// Fraction of the split node the pointer sits at along the divider's
    /// axis, in `0.0..=1.0`.
    pub(crate) fn divider_ratio_at(self, divider: &Divider, px: usize, py: usize) -> f64 {
        // Measure over the node's full cell extent (slots trim half a gap
        // on each side), so the ratio maps 1:1 onto the layout's cells.
        let (bx, by, _, _) = self.pane_slot_px(divider.bounds);
        let lead = self.pane_gap / 2;
        let (pos, len) = match divider.axis {
            Axis::Horizontal => (
                px.saturating_sub(bx.saturating_sub(lead)),
                divider.bounds.cols.saturating_mul(self.cell_w),
            ),
            Axis::Vertical => (
                py.saturating_sub(by.saturating_sub(lead)),
                divider.bounds.rows.saturating_mul(self.cell_h),
            ),
        };
        if len == 0 {
            return 0.5;
        }
        (pos as f64 / len as f64).clamp(0.0, 1.0)
    }

    /// Exact cell geometry used by mux-only tests and non-windowed callers.
    #[cfg(test)]
    pub(crate) fn tight(cell_w: usize, cell_h: usize) -> Self {
        Self {
            cell_w: cell_w.max(1),
            cell_h: cell_h.max(1),
            window_pad: 0,
            slack_x: 0,
            slack_y: 0,
            pane_gap: 0,
            rail_gap: 0,
            inner_pad: 0,
            top_chrome_px: 0,
            pane_header_px: 0,
            scrollbar_gutter_px: 0,
            rail_side: RailSide::Off,
            rail_px: 0,
            rail_chip_cols: 0,
            sidebar_px: 0,
            chrome: ChromeGeom::CLASSIC,
        }
    }

    /// Vertical origin of the tab strip, below a top Spaces rail.
    pub(crate) fn tab_strip_y(self) -> usize {
        if self.rail_side == RailSide::Top {
            self.rail_px
        } else {
            0
        }
    }

    /// Chrome reserved above the pane area: top rail, then tab strip.
    pub(crate) fn chrome_top(self) -> usize {
        let rail = if self.rail_side == RailSide::Top {
            self.rail_px
        } else {
            0
        };
        self.top_chrome_px
            .saturating_add(rail)
            .saturating_add(self.pane_header_px)
    }

    /// Chrome reserved below the pane area (a bottom rail).
    pub(crate) fn chrome_bottom(self) -> usize {
        if self.rail_side == RailSide::Bottom {
            self.rail_px
        } else {
            0
        }
    }

    /// Chrome reserved left of the pane area (a left rail, or the sidebar).
    pub(crate) fn chrome_left(self) -> usize {
        if self.rail_side == RailSide::Left {
            self.rail_px
        } else {
            0
        }
        .saturating_add(self.sidebar_px)
    }

    /// Chrome reserved right of the pane area (a right rail).
    pub(crate) fn chrome_right(self) -> usize {
        if self.rail_side == RailSide::Right {
            self.rail_px
        } else {
            0
        }
    }

    fn horizontal_inset(self) -> usize {
        self.inner_pad
            .saturating_mul(2)
            .saturating_add(self.pane_gap)
            .saturating_add(self.scrollbar_gutter_px)
    }

    fn vertical_inset(self) -> usize {
        self.inner_pad
            .saturating_mul(2)
            .saturating_add(self.pane_gap)
            .saturating_add(self.chrome.pane_header())
    }

    fn cells_for_pixels(pixels: usize, cell: usize) -> usize {
        pixels.saturating_add(cell.saturating_sub(1)) / cell.max(1)
    }

    fn min_cols(self) -> usize {
        DEFAULT_MIN_COLS
            .saturating_add(Self::cells_for_pixels(self.horizontal_inset(), self.cell_w))
    }

    fn min_rows(self) -> usize {
        DEFAULT_MIN_ROWS.saturating_add(Self::cells_for_pixels(self.vertical_inset(), self.cell_h))
    }

    /// Full slot for a layout cell rectangle, including chrome.
    pub(crate) fn pane_slot_px(self, rect: CellRect) -> (usize, usize, usize, usize) {
        let leading_gap = self.pane_gap / 2;
        let x = self
            .window_pad
            .saturating_add(self.slack_x)
            .saturating_add(self.chrome_left())
            .saturating_add(rect.col.saturating_mul(self.cell_w))
            .saturating_add(leading_gap);
        let y = self
            .window_pad
            .saturating_add(self.slack_y)
            .saturating_add(self.chrome_top())
            .saturating_add(rect.row.saturating_mul(self.cell_h))
            .saturating_add(leading_gap);
        let width = rect
            .cols
            .saturating_mul(self.cell_w)
            .saturating_sub(self.pane_gap);
        let height = rect
            .rows
            .saturating_mul(self.cell_h)
            .saturating_sub(self.pane_gap);
        (x, y, width, height)
    }

    /// Space inside a pane slot available to the terminal, before rounding
    /// down to whole cells.
    fn pane_avail_px(self, rect: CellRect) -> (usize, usize, usize, usize) {
        let (x, y, width, height) = self.pane_slot_px(rect);
        let header = self.chrome.pane_header();
        (
            x.saturating_add(self.inner_pad),
            y.saturating_add(self.inner_pad).saturating_add(header),
            width.saturating_sub(self.inner_pad.saturating_mul(2)),
            height
                .saturating_sub(self.inner_pad.saturating_mul(2))
                .saturating_sub(header),
        )
    }

    /// Terminal content box inside a pane slot: exactly whole cells, centred
    /// in the space available.
    ///
    /// Rounding matters. `content_cells` floor-divides, so a box sized to the
    /// raw available space leaves up to `cell_h - 1` pixels that no glyph row
    /// ever paints — and the pane backdrop painted underneath shows through
    /// them as a band in a colour the cells never use. Whole cells only, and
    /// the surplus becomes padding split evenly on both sides.
    pub(crate) fn pane_content_px(self, rect: CellRect) -> (usize, usize, usize, usize) {
        let (x, y, avail_w, avail_h) = self.pane_avail_px(rect);
        let (cols, rows) = self.content_cells(rect);
        let used_w = cols.saturating_mul(self.cell_w);
        let used_h = rows.saturating_mul(self.cell_h);
        // The scrollbar gutter stays on the right; it is not free space.
        let extra_w = avail_w
            .saturating_sub(self.scrollbar_gutter_px)
            .saturating_sub(used_w);
        let extra_h = avail_h.saturating_sub(used_h);
        (
            x.saturating_add(extra_w / 2),
            y.saturating_add(extra_h / 2),
            used_w,
            used_h,
        )
    }

    /// PTY dimensions that fit wholly inside the pane content box.
    pub(crate) fn content_cells(self, rect: CellRect) -> (usize, usize) {
        let (_, _, width, height) = self.pane_avail_px(rect);
        let width = width.saturating_sub(self.scrollbar_gutter_px);
        (
            (width / self.cell_w.max(1)).max(DEFAULT_MIN_COLS),
            (height / self.cell_h.max(1)).max(DEFAULT_MIN_ROWS),
        )
    }

    /// Last cell's right edge in pixels, then the gutter, must fit in the slot.
    #[cfg(test)]
    pub(crate) fn cells_fit_left_of_gutter(self, rect: CellRect) -> bool {
        let (slot_x, _, slot_w, _) = self.pane_slot_px(rect);
        let (cx, _, _, _) = self.pane_content_px(rect);
        let (cols, _) = self.content_cells(rect);
        let last_cell_right = cx.saturating_add(cols.saturating_mul(self.cell_w));
        let bar_left = slot_x
            .saturating_add(slot_w)
            .saturating_sub(SCROLLBAR_GUTTER_PX.min(slot_w));
        last_cell_right <= bar_left
    }

    /// Track box for the host scrollbar: right `SCROLLBAR_GUTTER_PX` of the slot,
    /// vertically aligned with the content box.
    pub(crate) fn scrollbar_px(self, rect: CellRect) -> (usize, usize, usize, usize) {
        let (slot_x, _, slot_w, _) = self.pane_slot_px(rect);
        let (_, content_y, _, content_h) = self.pane_content_px(rect);
        let bar_w = SCROLLBAR_GUTTER_PX.min(slot_w);
        (
            slot_x.saturating_add(slot_w.saturating_sub(bar_w)),
            content_y,
            bar_w,
            content_h,
        )
    }
}

/// What a [`PaneRuntime`] reads its content from.
pub(crate) const EMPTY_SPACE_PROGRAM: &str = "__pmux_empty_space_view__";

enum Backing {
    Empty,
    Pty {
        session: PtySession,
        from_pty_rx: mpsc::Receiver<std::io::Result<Vec<u8>>>,
    },
    Log(attach_log::LogPane),
}

#[derive(Clone, Copy)]
enum PtyRoute {
    DirectLocal,
    Forwarded,
}

#[cfg(native_transport)]
struct NativeFlow<'a> {
    owner: &'a mut crate::native::launch::BoundNative,
    session: &'a PtySession,
    columns: usize,
    rows: &'a mut usize,
    outer_rows: usize,
    cell_width: usize,
    cell_height: usize,
    now: Instant,
}

#[cfg(native_transport)]
impl capability::CapabilityHost for NativeFlow<'_> {
    fn before_bytes(&mut self, _emulator: &Emulator) -> bool {
        self.owner.authority.pty_bytes(self.now).unwrap_or(true)
    }

    fn capability_reply(
        &mut self,
        query: prismattyc_protocol::CapabilityQuery,
        emulator: &mut Emulator,
        to_child: &mpsc::SyncSender<ChildWrite>,
    ) -> QueryReply {
        use crate::native::{authority::Geometry, profile};
        if query.max_version.major != 0
            || query.max_version.minor < 4
            || !self.owner.authority.available()
        {
            return QueryReply::Pass;
        }
        let geometry = (|| {
            Geometry::new(
                self.columns.try_into().ok()?,
                self.outer_rows.try_into().ok()?,
                self.cell_width.try_into().ok()?,
                self.cell_height.try_into().ok()?,
            )
        })();
        let Some(geometry) = geometry else {
            self.owner.authority.close();
            return QueryReply::Pass;
        };
        let now = self.now;
        if self.owner.authority.geometry() != geometry
            && self.owner.authority.resize(geometry, now).is_err()
        {
            return QueryReply::Pass;
        }
        if *self.rows != self.outer_rows {
            if self
                .session
                .resize(pty_size(
                    self.columns,
                    self.outer_rows,
                    self.cell_width,
                    self.cell_height,
                ))
                .is_err()
            {
                self.owner.authority.close();
                return QueryReply::Pass;
            }
            emulator.resize(self.columns, self.outer_rows);
            *self.rows = self.outer_rows;
        }
        let id = std::num::NonZeroU32::new(query.request_id.get()).unwrap();
        let offer = match self.owner.authority.prepare_offer(id, now) {
            Ok(offer) => offer,
            Err(_) => {
                self.owner.authority.close();
                return QueryReply::Pass;
            }
        };
        let Some(bytes) = profile::encode_reply(&offer) else {
            self.owner.authority.close();
            return QueryReply::Pass;
        };
        let message = ChildWrite::capability(bytes, CapabilityGrant::Native(offer.receipt));
        if to_child.try_send(message).is_err() {
            let _ = self.owner.authority.pty_bytes(now);
        }
        QueryReply::Answered
    }
}

/// Marker inherited by nested `pmux-attach`. Attach suppresses the
/// space/session identity overlay when this is set; the host rail and tab
/// title already show those names.
fn host_pane_env() -> BTreeMap<String, String> {
    BTreeMap::from([(String::from("PRISMATTYC_HOST"), String::from("1"))])
}

/// How a host attach spawn reaches its pane log.
struct AttachPlan {
    session_key: String,
    /// `--host-pane-id PANE PID`: attach to exactly this pane and child.
    exact: Option<(u64, u32)>,
    space_id: Option<String>,
}

impl AttachPlan {
    /// Blocking: connects to pmuxd and takes a snapshot. The synchronous
    /// spawn path runs it on the caller's thread; the async path runs it on a
    /// connect worker.
    fn connect(&self) -> Result<attach_log::LogConnection> {
        let connection = match self.exact {
            Some((pane, pid)) => {
                attach_log::LogConnection::exact_pane(&self.session_key, pane, pid)?
            }
            None => attach_log::LogConnection::open(&self.session_key)?,
        };
        if let Some(owner) = self.space_id.as_deref() {
            connection.require_space(owner)?;
        }
        Ok(connection)
    }

    /// A failed connect without these keeps the nested PTY child.
    fn failure_is_fatal(&self) -> bool {
        self.exact.is_some() || self.space_id.is_some()
    }
}

/// Resolve a `pmux attach --session-id ID` spawn to a pane-log plan, unless
/// `PRISMATTYC_ATTACH_PTY=1` asks for the older nested child.
fn attach_plan(
    program: &str,
    child_args: &[String],
    space_id: Option<&str>,
) -> Result<Option<AttachPlan>> {
    let Some(session_key) = attach_log::attach_target(program, child_args) else {
        return Ok(None);
    };
    let space_id = space_id.map(str::to_owned);
    if let Some(index) = child_args.iter().position(|arg| arg == "--host-pane-id") {
        let pane = child_args
            .get(index + 1)
            .context("missing target pane")?
            .parse()?;
        let pid = child_args
            .get(index + 2)
            .context("missing target process")?
            .parse()?;
        return Ok(Some(AttachPlan {
            session_key,
            exact: Some((pane, pid)),
            space_id,
        }));
    }
    if attach_log::pty_fallback_requested() && space_id.is_none() {
        return Ok(None);
    }
    Ok(Some(AttachPlan {
        session_key,
        exact: None,
        space_id,
    }))
}

/// Resolve a `pmux attach --session-id ID` spawn to a live pane log, unless
/// `PRISMATTYC_ATTACH_PTY=1` asks for the older nested child.
fn log_backed_attach(
    program: &str,
    child_args: &[String],
    space_id: Option<&str>,
) -> Result<Option<attach_log::LogConnection>> {
    let Some(plan) = attach_plan(program, child_args, space_id)? else {
        return Ok(None);
    };
    match plan.connect() {
        Ok(connection) => Ok(Some(connection)),
        Err(error) if plan.failure_is_fatal() => Err(error),
        Err(error) => {
            eprintln!(
                "prismattyc-host: subscribe session {} failed: {error:#}",
                plan.session_key
            );
            Ok(None)
        }
    }
}

fn new_emulator(
    cols: usize,
    rows: usize,
    experimental: Experimental,
    alt_screen_scrollback: bool,
    cell_w: usize,
    cell_h: usize,
) -> Emulator {
    let mut emulator = if experimental.collects_apc() {
        Emulator::new_experimental(cols, rows, MAX_SCROLLBACK)
    } else {
        Emulator::new(cols, rows, MAX_SCROLLBACK)
    };
    emulator.set_retain_alt_history(alt_screen_scrollback);
    emulator.set_cell_pixels(cell_w as u32, cell_h as u32);
    emulator
}

/// A pmuxd connection in flight on a connect worker thread. The host never
/// waits on it: [`PaneRuntime::poll_connect`] takes the result with `try_recv`.
struct PaneConnect {
    rx: mpsc::Receiver<Result<attach_log::LogConnection>>,
    wake: Option<Wake>,
    kind: ConnectKind,
}

enum ConnectKind {
    /// A new attach pane showing "connecting" until the log replica is ready.
    /// Bytes typed meanwhile wait in `to_child_rx` for the replica's writer.
    Open {
        to_child_rx: mpsc::Receiver<ChildWrite>,
        space_id: Option<String>,
        fallback: PtyFallback,
        /// The pmuxd pane this open targets when the argv names it
        /// (`--host-pane-id`), so callers can match the pane before the
        /// connect lands.
        target_pane: Option<u64>,
    },
    /// A PTY pane whose nested attach is being replaced by a log replica.
    /// The result applies only while the adoption it was started for is
    /// still the pane's: same attach mark generation, attach process alive.
    Promote {
        session_name: String,
        generation: u64,
        attach_pid: Option<u32>,
    },
}

/// What to run when an attach connect fails and the pane may use a PTY child.
struct PtyFallback {
    pane: PaneId,
    program: String,
    child_args: Vec<String>,
    cwd: Option<PathBuf>,
}

/// Run `work` on a named worker thread and wake the host when it finishes.
fn start_connect(
    name: String,
    wake: Option<Wake>,
    work: impl FnOnce() -> Result<attach_log::LogConnection> + Send + 'static,
) -> Result<mpsc::Receiver<Result<attach_log::LogConnection>>> {
    let (tx, rx) = mpsc::channel();
    let worker_wake = wake;
    thread::Builder::new().name(name).spawn(move || {
        let _ = tx.send(work());
        if let Some(wake) = worker_wake {
            wake();
        }
    })?;
    Ok(rx)
}

/// One leaf's independent PTY/emulator and client-local view state.
///
/// Two backings. A **PTY pane** owns `session` and reads bytes off
/// `from_pty_rx`. A **log-backed pane** owns `log` instead: it subscribes to
/// a pmuxd pane event log and feeds the same emulator, so an attached mux
/// session no longer costs a nested `pmux attach` child and a second
/// emulator. Both write input through `to_child_tx`.
pub(crate) struct PaneRuntime {
    pub(crate) emulator: Emulator,
    session: Option<PtySession>,
    #[cfg(native_transport)]
    native: Option<crate::native::launch::BoundNative>,
    #[cfg(native_transport)]
    last_native_damage: Option<crate::native::frame::FrameContext>,
    from_pty_rx: Option<mpsc::Receiver<std::io::Result<Vec<u8>>>>,
    /// Set on a log-backed attach pane. Mutually exclusive with `session`.
    log: Option<attach_log::LogPane>,
    pending_log_batch: Option<PendingLogBatch>,
    /// Last ordered state snapshot accepted from the attach reader.
    restore_state_seq: Option<u64>,
    /// Exit text from a log `Exited` event, for the gone-pane placeholder.
    log_exit_reason: Option<String>,
    /// Toast after a log-backed writer dies. Pane stays read-only.
    log_write_notice: Option<String>,
    /// Host-side policy diagnostics for frames superseded before delivery.
    policy_superseded_frames: usize,
    policy_superseded_bytes: usize,
    policy_batches: usize,
    policy_frames: usize,
    pub(crate) to_child_tx: mpsc::SyncSender<ChildWrite>,
    grant_rx: mpsc::Receiver<CapabilityGrant>,
    view_id: ViewerId,
    experimental: Experimental,
    /// Opt-in alternate-screen scrollback retention (B1 gate, default off).
    pub(crate) alt_screen_scrollback: bool,
    pub(crate) cols: usize,
    /// Full pane content height.
    pub(crate) outer_rows: usize,
    /// Current guest PTY height. Equal to `outer_rows` once a resize has
    /// been applied to the guest.
    pub(crate) rows: usize,
    pub(crate) selection: Selection,
    pub(crate) keyboard_select_mode: bool,
    /// Rows above live bottom (primary history). Zero is the live view.
    pub(crate) view_scroll: usize,
    /// Live bottom moved while this pane is scrolled (chip `· new`).
    pub(crate) scroll_new_output: bool,
    pub(crate) last_content_epoch: u64,
    log_grid: Vec<Vec<LogCellSnapshot>>,
    log_hyperlinks: HashSet<Arc<str>>,
    pub(crate) child_alive: bool,
    /// Exit status captured when the PTY is first reaped. Keeping it here
    /// lets attached-pane cleanup distinguish a successful exit from a
    /// failed one after `try_wait` has consumed the status.
    exit_status: Option<portable_pty::ExitStatus>,
    /// Pane title from the child's OSC 0/2: a `pmux rename-pane`
    /// title or guest status relayed by pmux-attach, or a local shell's own
    /// title. Shown on the strip handle hover.
    pub(crate) title: Option<String>,
    /// The user renamed this pane. While set, OSC 0/2 titles from
    /// the child are ignored, like tmux `allow-rename off`; an empty rename
    /// clears it and the child's title shows again.
    pub(crate) title_pinned: bool,
    /// Mux session this pane attached, if any. Local shells are None.
    attach_session: Option<String>,
    attach_name: Option<String>,
    /// Shown after an attach child exits; the layout slot stays.
    placeholder: Option<Placeholder>,
    /// Bumped whenever the pane's attach mark is set or cleared, so a pending
    /// promote can tell the adoption it started for has ended.
    attach_generation: u64,
    /// Pmuxd connection running off the main thread (PR 7 of the render
    /// thread plan). `None` unless async pane connect is on.
    connect: Option<PaneConnect>,
    /// Explicit local terminal; do not discard it as a launch placeholder.
    keep_local: bool,
    /// New terminal content arrived while another pane was focused.
    pub(crate) unseen_output: bool,
    /// MailAttention depth. Independent of `unseen_output`.
    pub(crate) mail_depth: u32,
    /// When visible content last changed, on any pane (focused included).
    pub(crate) last_output_at: Option<Instant>,
    /// DECTCEM flips faster than [`VISIBILITY_STORM_MS`].
    visibility_storm: VisibilityStorm,
    /// Unfocused pane was streaming when focus left; badge once it goes quiet.
    finish_watch: bool,
    /// Until then, content changes are the host's own doing (a resize it
    /// asked for and the program's redraw, or the catch-up replay of an
    /// attach), not new output: they do not badge the pane.
    output_quiet_until: Option<Instant>,
    /// Latest agent-attention message for this pane until it is focused.
    pub(crate) attention: Option<String>,
    /// Server-reported size owner for the chip.
    pub(crate) size_owner: Option<SizeOwner>,
    /// Cell pixel size reported on the PTY (`ws_xpixel`/`ws_ypixel` are the
    /// full window in pixels = cols*cell_w, rows*cell_h). Zero used to make
    /// Kitty-graphics producers emit tiny bitmaps.
    cell_w: usize,
    cell_h: usize,
}

struct PendingLogBatch {
    snapshot_ansi: Option<Vec<u8>>,
    snapshot_offset: usize,
    events: std::collections::VecDeque<prismattyc_mux::PaneLogFrame>,
    event_offset: usize,
    replay_through: u64,
    reservation: attach_log::HostReservation,
    counters: attach_log::PolicyCounters,
    event_count: usize,
}

impl PaneRuntime {
    pub(crate) fn content(&self) -> crate::content::Content<'_> {
        crate::content::Content::select(
            self.emulator.screen(),
            self.view_scroll,
            #[cfg(native_transport)]
            self.native
                .as_ref()
                .and_then(|native| native.authority.scene())
                .map(Arc::as_ref),
        )
    }

    pub(crate) fn selectable_content(
        &mut self,
    ) -> (crate::content::Content<'_>, &mut Selection, &mut usize) {
        let content = crate::content::Content::select(
            self.emulator.screen(),
            self.view_scroll,
            #[cfg(native_transport)]
            self.native
                .as_ref()
                .and_then(|native| native.authority.scene())
                .map(Arc::as_ref),
        );
        (content, &mut self.selection, &mut self.view_scroll)
    }

    #[cfg(native_transport)]
    pub(crate) fn invalidate_native_paint(&mut self) {
        self.last_native_damage = None;
    }

    pub(crate) fn native_diagnostics(&self) -> Option<serde_json::Value> {
        #[cfg(native_transport)]
        {
            let native = self.native.as_ref()?;
            let frame = native.authority.scene().map(|scene| scene.frame());
            Some(serde_json::json!({
                "available": native.authority.available(),
                "worker_max_turn_us": native.authority.max_turn_us(),
                "ui_poll_last_us": native.authority.ui_poll_last_us(),
                "ui_poll_max_us": native.authority.ui_poll_max_us(),
                "generation": native.authority.epoch().get(),
                "child_pid": native.identity().pid(),
                "child_birth": native.identity().birth(),
                "installed_frame": frame.map(|frame| serde_json::json!({
                    "sequence": frame.context.sequence.get(),
                    "metrics": frame.context.metrics.get(),
                    "columns": frame.context.columns,
                    "rows": frame.context.rows,
                    "placements": frame.placements.len(),
                })),
            }))
        }
        #[cfg(not(native_transport))]
        {
            None
        }
    }

    /// Minted for every runtime, including plain terminals. A replacement in
    /// the same pane slot must not inherit transient chrome from its predecessor.
    pub(crate) fn view_identity(&self) -> ViewerId {
        self.view_id
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn(
        pane: PaneId,
        program: &str,
        child_args: &[String],
        cols: usize,
        rows: usize,
        cwd: Option<&Path>,
        experimental: Experimental,
        alt_screen_scrollback: bool,
        wake: Option<Wake>,
        cell_w: usize,
        cell_h: usize,
        space_id: Option<&str>,
        async_connect: bool,
    ) -> Result<Self> {
        let cell_w = cell_w.max(1);
        let cell_h = cell_h.max(1);
        if program == EMPTY_SPACE_PROGRAM {
            let (tx, _rx) = mpsc::sync_channel(1);
            let (_grant_tx, grant_rx) = mpsc::channel();
            let mut runtime = Self::assemble(
                Backing::Empty,
                tx,
                grant_rx,
                cols,
                rows,
                experimental,
                alt_screen_scrollback,
                cell_w,
                cell_h,
            )?;
            runtime.child_alive = false;
            runtime.placeholder = Some(Placeholder {
                reason: "empty space".into(),
                gone: false,
            });
            return Ok(runtime);
        }
        if async_connect {
            if let Some(plan) = attach_plan(program, child_args, space_id)? {
                let fallback = PtyFallback {
                    pane,
                    program: program.to_owned(),
                    child_args: child_args.to_vec(),
                    cwd: cwd.map(Path::to_path_buf),
                };
                let name = plan.session_key.clone();
                let space_id = plan.space_id.clone();
                let target_pane = plan.exact.map(|(pane, _)| pane);
                return Self::spawn_connecting(
                    name,
                    move || plan.connect(),
                    space_id,
                    target_pane,
                    fallback,
                    cols,
                    rows,
                    experimental,
                    alt_screen_scrollback,
                    wake,
                    cell_w,
                    cell_h,
                );
            }
        }
        // `pmux attach --session-id ID` becomes a log subscription,
        // not a PTY child. Any failure here keeps the old nested child.
        if let Some(connection) = log_backed_attach(program, child_args, space_id)? {
            match Self::spawn_log_backed(
                pane,
                connection,
                cols,
                rows,
                experimental,
                alt_screen_scrollback,
                wake.clone(),
                cell_w,
                cell_h,
            ) {
                Ok(runtime) => return Ok(runtime),
                Err(error) if space_id.is_some() => return Err(error),
                Err(error) => eprintln!(
                    "prismattyc-host: log-backed attach failed, using pmux attach: {error:#}"
                ),
            }
        }
        Self::spawn_pty(
            pane,
            program,
            child_args,
            cols,
            rows,
            cwd,
            experimental,
            alt_screen_scrollback,
            wake,
            cell_w,
            cell_h,
            if attach_log::attach_target(program, child_args).is_some()
                || matches!(
                    Path::new(program)
                        .file_name()
                        .and_then(|name| name.to_str()),
                    Some("ssh" | "mosh" | "rsh")
                )
            {
                PtyRoute::Forwarded
            } else {
                PtyRoute::DirectLocal
            },
        )
    }

    /// A nested PTY child, the older backing and the fallback when a log
    /// connect fails.
    #[allow(clippy::too_many_arguments)]
    fn spawn_pty(
        pane: PaneId,
        program: &str,
        child_args: &[String],
        cols: usize,
        rows: usize,
        cwd: Option<&Path>,
        experimental: Experimental,
        alt_screen_scrollback: bool,
        wake: Option<Wake>,
        cell_w: usize,
        cell_h: usize,
        route: PtyRoute,
    ) -> Result<Self> {
        #[cfg(all(test, windows))]
        let test_shell = (child_args.is_empty() && matches!(program, "/bin/sh" | "sh"))
            .then(prismattyc_mux::platform::default_shell);
        #[cfg(all(test, windows))]
        let program = test_shell.as_deref().unwrap_or(program);
        let pty_size = pty_size(cols, rows, cell_w, cell_h);
        #[cfg(not(native_transport))]
        let mut session =
            PtySession::spawn_config(program, child_args, cwd, &host_pane_env(), pty_size)
                .with_context(|| {
                    format!(
                        "spawn {program:?} for pane {pane}{}",
                        cwd.map(|p| format!(" in {}", p.display()))
                            .unwrap_or_default()
                    )
                })?;
        #[cfg(not(native_transport))]
        let _ = route;
        #[cfg(native_transport)]
        let (mut session, mut native) = {
            let geometry = (|| {
                if !experimental.native || !matches!(route, PtyRoute::DirectLocal) || wake.is_none()
                {
                    return None;
                }
                crate::native::authority::Geometry::new(
                    cols.try_into().ok()?,
                    rows.try_into().ok()?,
                    cell_w.try_into().ok()?,
                    cell_h.try_into().ok()?,
                )
            })();
            let launched = crate::native::launch::spawn(
                program,
                child_args,
                cwd,
                &host_pane_env(),
                pty_size,
                geometry,
            )
            .with_context(|| format!("spawn {program:?} for pane {pane}"))?;
            (launched.session, launched.native)
        };
        #[cfg(native_transport)]
        if let (Some(owner), Some(wake)) = (&mut native, &wake) {
            if owner.authority.set_wake(wake.clone()).is_err() {
                owner.authority.close();
                native = None;
            }
        }
        let mut child_writer = session.take_input_writer()?;
        let mut pty_reader = session.take_reader()?;

        let (to_child_tx, to_child_rx) = mpsc::sync_channel::<ChildWrite>(TO_CHILD_CAP);
        let (grant_tx, grant_rx) = mpsc::channel();
        let writer = crate::paste_job::PtyWriter::new(to_child_rx);
        let exit_writer = writer.clone();
        let grant_wake = wake.clone();
        thread::Builder::new()
            .name(format!("prism-pane-{pane}-write"))
            .spawn(move || {
                writer.run(&mut child_writer, |features| {
                    let _ = grant_tx.send(features);
                    if let Some(wake) = &grant_wake {
                        wake();
                    }
                });
            })?;

        let (from_pty_tx, from_pty_rx) =
            mpsc::sync_channel::<std::io::Result<Vec<u8>>>(FROM_PTY_CAP);
        let exit_tx = from_pty_tx.clone();
        let exit_wake = wake.clone();
        let child_pid = session.process_id();
        thread::Builder::new()
            .name(format!("prism-pane-{pane}-wait"))
            .spawn(move || {
                wait_for_child_exit(child_pid);
                if child_pid.is_some() {
                    exit_writer.child_exited();
                }
                let _ = exit_tx.send(Ok(Vec::new()));
                if let Some(wake) = exit_wake {
                    wake();
                }
            })?;
        thread::Builder::new()
            .name(format!("prism-pane-{pane}-read"))
            .spawn(move || {
                let mut buf = vec![0u8; 8192];
                loop {
                    match pty_reader.read(&mut buf) {
                        Ok(0) => {
                            let _ = from_pty_tx.send(Ok(Vec::new()));
                            if let Some(wake) = &wake {
                                wake();
                            }
                            break;
                        }
                        Ok(n) => {
                            if from_pty_tx.send(Ok(buf[..n].to_vec())).is_err() {
                                break;
                            }
                            if let Some(wake) = &wake {
                                wake();
                            }
                        }
                        Err(error) => {
                            let _ = from_pty_tx.send(Err(error));
                            if let Some(wake) = &wake {
                                wake();
                            }
                            break;
                        }
                    }
                }
            })?;

        let runtime = Self::assemble(
            Backing::Pty {
                session,
                from_pty_rx,
            },
            to_child_tx,
            grant_rx,
            cols,
            rows,
            experimental,
            alt_screen_scrollback,
            cell_w,
            cell_h,
        )?;
        #[cfg(native_transport)]
        let runtime = {
            let mut runtime = runtime;
            runtime.native = native;
            runtime
        };
        Ok(runtime)
    }

    /// Attach a pmuxd session by subscribing to its pane event log.
    /// No PTY child, one emulator, real scrollback.
    #[allow(clippy::too_many_arguments)]
    fn spawn_log_backed(
        pane: PaneId,
        connection: attach_log::LogConnection,
        cols: usize,
        rows: usize,
        experimental: Experimental,
        alt_screen_scrollback: bool,
        wake: Option<Wake>,
        cell_w: usize,
        cell_h: usize,
    ) -> Result<Self> {
        let (to_child_tx, to_child_rx) = mpsc::sync_channel::<ChildWrite>(TO_CHILD_CAP);
        // Capability grants come from a native guest over its own PTY; a log
        // replica never sees one, so this end stays empty.
        let (_grant_tx, grant_rx) = mpsc::channel();
        let session_key = connection.session_key().to_string();
        let (server_cols, server_rows) = connection.initial_size;
        let pane_title = connection.pane_title.clone();
        let title_pinned = connection.title_pinned;
        let log = connection
            .into_pane(cols, rows, cell_w, cell_h, to_child_rx, wake)
            .with_context(|| format!("subscribe pane for session {session_key} (pane {pane})"))?;
        let mut runtime = Self::assemble(
            Backing::Log(log),
            to_child_tx,
            grant_rx,
            cols,
            rows,
            experimental,
            alt_screen_scrollback,
            cell_w,
            cell_h,
        )?;
        runtime.apply_server_title(&pane_title, title_pinned);
        // Regroup may create this viewer in a temporary half-width slot and
        // expand it before the writer sends its first resize. If the final
        // size already matches pmuxd, no Resize event is emitted. Start the
        // replica at the server's size so output cannot wrap at that temporary
        // width. Later Resize events still apply in log order.
        runtime
            .emulator
            .resize(server_cols.max(1), server_rows.max(1));
        Ok(runtime)
    }

    /// A pane that shows "connecting" at once while `connect` runs on a
    /// worker thread. [`Self::poll_connect`] swaps in the log replica, or the
    /// PTY fallback or an error placeholder when the connect fails.
    #[allow(clippy::too_many_arguments)]
    fn spawn_connecting(
        name: String,
        connect: impl FnOnce() -> Result<attach_log::LogConnection> + Send + 'static,
        space_id: Option<String>,
        target_pane: Option<u64>,
        fallback: PtyFallback,
        cols: usize,
        rows: usize,
        experimental: Experimental,
        alt_screen_scrollback: bool,
        wake: Option<Wake>,
        cell_w: usize,
        cell_h: usize,
    ) -> Result<Self> {
        let (to_child_tx, to_child_rx) = mpsc::sync_channel::<ChildWrite>(TO_CHILD_CAP);
        let (_grant_tx, grant_rx) = mpsc::channel();
        let mut runtime = Self::assemble(
            Backing::Empty,
            to_child_tx,
            grant_rx,
            cols,
            rows,
            experimental,
            alt_screen_scrollback,
            cell_w,
            cell_h,
        )?;
        let _ = runtime
            .emulator
            .feed(format!("\x1b[2J\x1b[H{name}\r\nConnecting...\r\n").as_bytes());
        let rx = start_connect(
            format!("prism-pane-{}-connect", fallback.pane),
            wake.clone(),
            connect,
        )?;
        runtime.connect = Some(PaneConnect {
            rx,
            wake,
            kind: ConnectKind::Open {
                to_child_rx,
                space_id,
                fallback,
                target_pane,
            },
        });
        Ok(runtime)
    }

    /// Start replacing this PTY pane's nested attach with a log replica
    /// without blocking. The PTY keeps running until the connect succeeds.
    fn start_promote(
        &mut self,
        pane: PaneId,
        socket: PathBuf,
        session_key: String,
        session_name: String,
        attach_pid: Option<u32>,
        wake: Option<Wake>,
    ) -> Result<()> {
        let generation = self.attach_generation;
        let rx = start_connect(
            format!("prism-pane-{pane}-promote"),
            wake.clone(),
            move || attach_log::LogConnection::open_on(&socket, &session_key),
        )?;
        self.connect = Some(PaneConnect {
            rx,
            wake,
            kind: ConnectKind::Promote {
                session_name,
                generation,
                attach_pid,
            },
        });
        Ok(())
    }

    fn remote_id(&self) -> Option<u64> {
        if let Some(log) = self.log.as_ref() {
            return Some(log.pane_id);
        }
        match self.connect.as_ref().map(|connect| &connect.kind) {
            Some(ConnectKind::Open { target_pane, .. }) => *target_pane,
            _ => None,
        }
    }

    /// Apply a finished connect, if any. Never blocks. True when the pane's
    /// backing changed and needs a repaint.
    fn poll_connect(&mut self) -> bool {
        let Some(connect) = self.connect.as_ref() else {
            return false;
        };
        let result = match connect.rx.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => {
                Err(anyhow::anyhow!("pane connect worker stopped"))
            }
        };
        let Some(connect) = self.connect.take() else {
            return false;
        };
        match connect.kind {
            ConnectKind::Open {
                to_child_rx,
                space_id,
                fallback,
                target_pane: _,
            } => self.finish_open(result, to_child_rx, space_id, fallback, connect.wake),
            ConnectKind::Promote {
                session_name,
                generation,
                attach_pid,
            } => self.finish_promote(result, &session_name, generation, attach_pid, connect.wake),
        }
    }

    fn finish_open(
        &mut self,
        result: Result<attach_log::LogConnection>,
        to_child_rx: mpsc::Receiver<ChildWrite>,
        space_id: Option<String>,
        fallback: PtyFallback,
        wake: Option<Wake>,
    ) -> bool {
        // A connection that fails to start its threads has already consumed
        // the queue; a failed connect leaves it for the PTY fallback.
        let (error, queued) = match result {
            Ok(connection) => match self.install_log(connection, to_child_rx, wake.clone()) {
                Ok(()) => return true,
                Err(error) => (error, None),
            },
            Err(error) => (error, Some(to_child_rx)),
        };
        if space_id.is_some() {
            self.show_error_placeholder(&fallback.child_args, &format!("{error:#}"));
            return true;
        }
        eprintln!("prismattyc-host: log-backed attach failed, using pmux attach: {error:#}");
        match Self::spawn_pty(
            fallback.pane,
            &fallback.program,
            &fallback.child_args,
            self.cols,
            self.outer_rows,
            fallback.cwd.as_deref(),
            self.experimental,
            self.alt_screen_scrollback,
            wake,
            self.cell_w,
            self.cell_h,
            PtyRoute::Forwarded,
        ) {
            Ok(mut pty) => {
                // Keys accepted while "Connecting..." showed go to the child.
                for write in queued.iter().flat_map(|queue| queue.try_iter()) {
                    let _ = pty.to_child_tx.try_send(write);
                }
                pty.attach_session = self.attach_session.take();
                pty.attach_name = self.attach_name.take();
                *self = pty;
            }
            Err(error) => self.show_error_placeholder(&fallback.child_args, &format!("{error:#}")),
        }
        true
    }

    fn show_error_placeholder(&mut self, child_args: &[String], reason: &str) {
        let name = self
            .attach_name
            .clone()
            .or_else(|| attach_log::attach_target("pmux-attach", child_args))
            .unwrap_or_else(|| "session".into());
        self.placeholder = Some(Placeholder {
            reason: reason.to_owned(),
            gone: false,
        });
        self.child_alive = false;
        write_placeholder_screen(self, &name, reason, false);
    }

    fn finish_promote(
        &mut self,
        result: Result<attach_log::LogConnection>,
        session_name: &str,
        generation: u64,
        attach_pid: Option<u32>,
        wake: Option<Wake>,
    ) -> bool {
        // The adoption may have ended, or the nested attach or shell exited,
        // while the connect ran. Replacing the PTY then would install a
        // session the user left and kill the shell they are still using, so
        // check the live process state, not only what the last drain saw.
        let child_exited = self
            .session
            .as_mut()
            .is_some_and(|session| session.try_wait().ok().flatten().is_some());
        if self.session.is_none()
            || self.log.is_some()
            || !self.child_alive
            || self.placeholder.is_some()
            || child_exited
            || self.attach_generation != generation
            || attach_pid.is_some_and(|pid| !prismattyc_mux::procinfo::pid_alive(pid))
        {
            return false;
        }
        let connection = match result {
            Ok(connection) => connection,
            Err(error) => {
                eprintln!("prismattyc-host: promote session {session_name} failed: {error:#}");
                return false;
            }
        };
        let resolved = connection.session_key().to_string();
        let (to_child_tx, to_child_rx) = mpsc::sync_channel::<ChildWrite>(TO_CHILD_CAP);
        if let Err(error) = self.install_log(connection, to_child_rx, wake) {
            eprintln!("prismattyc-host: promote session {session_name} failed: {error:#}");
            return false;
        }
        self.to_child_tx = to_child_tx;
        if let Some(mut session) = self.session.take() {
            session.kill_and_reap();
        }
        self.from_pty_rx = None;
        self.attach_session = Some(resolved);
        self.attach_name = Some(session_name.to_string());
        true
    }

    /// Make this pane a replica of `connection`: a fresh emulator at the
    /// server's size, fed by the pane log. The caller owns what happens to
    /// the previous backing.
    fn install_log(
        &mut self,
        connection: attach_log::LogConnection,
        to_child_rx: mpsc::Receiver<ChildWrite>,
        wake: Option<Wake>,
    ) -> Result<()> {
        let (server_cols, server_rows) = connection.initial_size;
        let pane_title = connection.pane_title.clone();
        let title_pinned = connection.title_pinned;
        let session_key = connection.session_key().to_string();
        let log = connection
            .into_pane(
                self.cols,
                self.outer_rows,
                self.cell_w,
                self.cell_h,
                to_child_rx,
                wake,
            )
            .with_context(|| format!("subscribe pane for session {session_key}"))?;
        #[cfg(native_transport)]
        if let Some(mut native) = self.native.take() {
            native.authority.close();
        }
        self.emulator = new_emulator(
            self.cols,
            self.outer_rows,
            self.experimental,
            self.alt_screen_scrollback,
            self.cell_w,
            self.cell_h,
        );
        self.log = Some(log);
        self.output_quiet_until = Some(Instant::now() + QUIET_GAP);
        self.restore_state_seq = None;
        self.log_exit_reason = None;
        self.log_write_notice = None;
        self.selection.clear();
        self.keyboard_select_mode = false;
        self.view_scroll = 0;
        self.scroll_new_output = false;
        self.child_alive = true;
        self.placeholder = None;
        self.apply_server_title(&pane_title, title_pinned);
        // Same size rule as `spawn_log_backed`: start at the server's size so
        // output cannot wrap at a temporary slot width.
        self.emulator.resize(server_cols.max(1), server_rows.max(1));
        self.last_content_epoch = self.emulator.screen().content_epoch();
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn assemble(
        backing: Backing,
        to_child_tx: mpsc::SyncSender<ChildWrite>,
        grant_rx: mpsc::Receiver<CapabilityGrant>,
        cols: usize,
        rows: usize,
        experimental: Experimental,
        alt_screen_scrollback: bool,
        cell_w: usize,
        cell_h: usize,
    ) -> Result<Self> {
        let emulator = new_emulator(
            cols,
            rows,
            experimental,
            alt_screen_scrollback,
            cell_w,
            cell_h,
        );
        let last_content_epoch = emulator.screen().content_epoch();
        let mut viewer_bytes = [0u8; 16];
        getrandom::fill(&mut viewer_bytes)
            .map_err(|error| anyhow::anyhow!("mint pane view identity: {error}"))?;
        let (session, from_pty_rx, log) = match backing {
            Backing::Empty => (None, None, None),
            Backing::Pty {
                session,
                from_pty_rx,
            } => (Some(session), Some(from_pty_rx), None),
            Backing::Log(log) => (None, None, Some(log)),
        };
        Ok(Self {
            emulator,
            session,
            #[cfg(native_transport)]
            native: None,
            #[cfg(native_transport)]
            last_native_damage: None,
            from_pty_rx,
            log,
            pending_log_batch: None,
            restore_state_seq: None,
            log_exit_reason: None,
            log_write_notice: None,
            policy_superseded_frames: 0,
            policy_superseded_bytes: 0,
            policy_batches: 0,
            policy_frames: 0,
            to_child_tx,
            grant_rx,
            view_id: ViewerId::from_bytes(viewer_bytes),
            experimental,
            alt_screen_scrollback,
            cols,
            outer_rows: rows,
            rows,
            selection: Selection::default(),
            keyboard_select_mode: false,
            view_scroll: 0,
            scroll_new_output: false,
            last_content_epoch,
            log_grid: Vec::new(),
            log_hyperlinks: HashSet::new(),
            child_alive: true,
            exit_status: None,
            title: None,
            title_pinned: false,
            attach_session: None,
            attach_name: None,
            placeholder: None,
            attach_generation: 0,
            connect: None,
            keep_local: false,
            unseen_output: false,
            mail_depth: 0,
            last_output_at: None,
            visibility_storm: VisibilityStorm::new(),
            finish_watch: false,
            output_quiet_until: None,
            attention: None,
            size_owner: None,
            cell_w,
            cell_h,
        })
    }

    /// Output arrived recently enough that the pane reads as "working now".
    /// Unlike `unseen_output` this decays on its own and applies to the
    /// focused pane too.
    pub(crate) fn is_active_at(&self, now: Instant) -> bool {
        self.last_output_at
            .is_some_and(|at| now.duration_since(at) <= ACTIVE_WINDOW)
    }

    pub(crate) fn is_active(&self) -> bool {
        self.is_active_at(Instant::now())
    }

    /// A visibility storm is latched; the host blink timer owns the caret.
    pub(crate) fn caret_blink_latched(&self) -> bool {
        self.visibility_storm.latched
    }

    /// The storm has been quiet long enough to paint the child's visibility.
    pub(crate) fn visibility_storm_quiet(&self, now: Instant) -> bool {
        self.visibility_storm.quiet(now)
    }

    pub(crate) fn clear_visibility_storm(&mut self) {
        self.visibility_storm.latched = false;
    }

    fn snapshot_chunk(&self) -> ChunkSnapshot {
        let screen = self.emulator.screen();
        ChunkSnapshot {
            damage: screen.damage().clone(),
            cursor: screen.cursor(),
            shape: self.emulator.cursor_shape(),
            visible: self.emulator.cursor_visible(),
            blink: self.emulator.cursor_blink(),
            history: screen.history_len(),
            scrolled: screen.scrolled_lines(),
            images: image_stamp(self.emulator.images()),
        }
    }

    /// True when this chunk changed something the host should paint.
    /// A no-op rewrite does not refresh activity (`content_epoch`).
    fn visible_after_feed(&mut self, before: &ChunkSnapshot, now: Instant) -> bool {
        let structural = {
            let screen = self.emulator.screen();
            screen.damage() != &before.damage
                || screen.cursor() != before.cursor
                || screen.history_len() != before.history
                || screen.scrolled_lines() != before.scrolled
                || self.emulator.cursor_shape() != before.shape
                || self.emulator.cursor_blink() != before.blink
                || image_stamp(self.emulator.images()) != before.images
        };
        let visibility_changed = self.emulator.cursor_visible() != before.visible;
        chunk_needs_redraw(
            structural,
            visibility_changed,
            &mut self.visibility_storm,
            now,
        )
    }

    fn resize_cells(
        &mut self,
        cols: usize,
        rows: usize,
        cell_w: usize,
        cell_h: usize,
    ) -> Result<()> {
        let cell_w = cell_w.max(1);
        let cell_h = cell_h.max(1);
        if self.cols == cols
            && self.outer_rows == rows
            && self.cell_w == cell_w
            && self.cell_h == cell_h
        {
            return Ok(());
        }
        #[cfg(native_transport)]
        self.resize_native(cols, rows, cell_w, cell_h);
        self.cell_w = cell_w;
        self.cell_h = cell_h;
        self.cols = cols;
        self.outer_rows = rows;
        self.resize_guest(cols, rows.max(1))
    }

    fn resize_guest(&mut self, cols: usize, rows: usize) -> Result<()> {
        self.output_quiet_until = Some(Instant::now() + QUIET_GAP);
        // AC4: a log-backed pane owns no PTY. Host geometry goes to the
        // server as `Resize`; the server logs it at its byte position and
        // the replica emulator follows when that event arrives, so the
        // replica is never resized ahead of the log.
        if let Some(log) = self.log.as_ref() {
            log.request_resize(cols, rows, self.cell_w, self.cell_h);
            self.emulator
                .set_cell_pixels(self.cell_w as u32, self.cell_h as u32);
            self.cols = cols;
            self.rows = rows;
            return Ok(());
        }
        let size = pty_size(cols, rows, self.cell_w, self.cell_h);
        #[cfg(native_transport)]
        self.resize_native(cols, rows, self.cell_w, self.cell_h);
        let cells_changed = self.emulator.screen().columns() != cols || self.rows != rows;
        if let Some(session) = self.session.as_ref() {
            session.resize(size)?;
        }
        self.emulator
            .set_cell_pixels(self.cell_w as u32, self.cell_h as u32);
        if !cells_changed {
            return Ok(());
        }
        self.emulator.resize(cols, rows);
        self.selection.clear();
        self.keyboard_select_mode = false;
        self.view_scroll = 0;
        self.last_content_epoch = self.emulator.screen().content_epoch();
        self.cols = cols;
        self.rows = rows;
        Ok(())
    }

    #[cfg(native_transport)]
    fn resize_native(&mut self, cols: usize, rows: usize, cell_w: usize, cell_h: usize) {
        let Some(native) = &mut self.native else {
            return;
        };
        let geometry = (|| {
            crate::native::authority::Geometry::new(
                cols.try_into().ok()?,
                rows.try_into().ok()?,
                cell_w.try_into().ok()?,
                cell_h.try_into().ok()?,
            )
        })();
        match geometry {
            Some(geometry) if geometry != native.authority.geometry() => {
                let _ = native.authority.resize(geometry, Instant::now());
            }
            None => native.authority.close(),
            _ => {}
        }
        if !native.authority.available() {
            self.native = None;
        }
    }

    pub(crate) fn child_pid(&self) -> Option<u32> {
        self.session.as_ref().and_then(PtySession::process_id)
    }

    pub(crate) fn attach_policy_stats(&self) -> (usize, usize, usize, usize) {
        (
            self.policy_batches,
            self.policy_frames,
            self.policy_superseded_frames,
            self.policy_superseded_bytes,
        )
    }

    pub(crate) fn attach_queue_stats(&self) -> Option<attach_log::HostQueueStats> {
        self.log.as_ref().map(attach_log::LogPane::queue_stats)
    }

    pub(crate) fn attach_policy_notice(&self) -> Option<String> {
        let (batches, frames, superseded, bytes) = self.attach_policy_stats();
        (batches > 0).then(|| {
            format!(
                "attach policy active: {batches} batches / {frames} frames; coalesced {superseded} frames / {bytes} bytes"
            )
        })
    }

    /// Best-effort working directory for a new split: OSC 7 from the emulator,
    /// else the child process cwd (`/proc` on Linux, libproc on macOS).
    pub(crate) fn cwd_for_split(&self) -> Option<PathBuf> {
        if let Some(path) = self.emulator.cwd() {
            if path.is_absolute() {
                // Prefer existing dirs; still return path if it vanished mid-flight.
                return Some(path.to_path_buf());
            }
        }
        if let Some(pid) = self.child_pid() {
            if let Some(path) = prismattyc_mux::procinfo::cwd_of(pid) {
                return Some(path);
            }
        }
        None
    }

    #[cfg(test)]
    fn drain(&mut self) -> (bool, bool, bool) {
        self.drain_until(None)
    }

    fn drain_grants(&mut self) {
        #[cfg(native_transport)]
        while let Ok(CapabilityGrant::Native(receipt)) = self.grant_rx.try_recv() {
            if let Some(native) = &mut self.native {
                native.authority.authorize_written_offer(receipt);
            }
        }
        // Without native sessions no grant exists, so nothing can arrive.
        #[cfg(not(native_transport))]
        let _ = self.grant_rx.try_recv();
    }

    fn drain_until(&mut self, deadline: Option<Instant>) -> (bool, bool, bool) {
        self.drain_grants();
        let pointer_before = self.emulator.pointer_shape();
        // Observe the backing first (EOF, child exit) so a finished connect
        // is judged against what the pane is doing now. A swap asks for
        // another pass to read the new replica's first frames.
        let (dirty, content_changed, more) = self.drain_backing(deadline);
        #[cfg(native_transport)]
        let native_changed = !more && self.poll_native_at(Instant::now());
        #[cfg(not(native_transport))]
        let native_changed = false;
        let swapped = self.poll_connect();
        (
            dirty || swapped || native_changed || pointer_before != self.emulator.pointer_shape(),
            content_changed || swapped || native_changed,
            more || swapped,
        )
    }

    #[cfg(native_transport)]
    fn poll_native_at(&mut self, now: Instant) -> bool {
        let Some(native) = &mut self.native else {
            return false;
        };
        let before = native.authority.scene().cloned();
        let changed = match native.authority.poll(now) {
            Ok(changed) => changed,
            Err(error) => {
                eprintln!("prismattyc-host: {error}");
                self.native = None;
                true
            }
        };
        if changed {
            let after = self.native_scene();
            let grid_changed = match (before.as_ref(), after) {
                (Some(before), Some(after)) => {
                    before.frame().cells != after.frame().cells
                        || before.frame().clusters != after.frame().clusters
                }
                _ => true,
            };
            if grid_changed {
                self.selection.clear();
                self.keyboard_select_mode = false;
            }
            self.view_scroll = 0;
            self.last_output_at = Some(now);
        }
        changed
    }

    #[cfg(native_transport)]
    pub(crate) fn native_scene(&self) -> Option<&Arc<crate::native::scene::NativeScene>> {
        self.native.as_ref()?.authority.scene()
    }

    fn drain_backing(&mut self, deadline: Option<Instant>) -> (bool, bool, bool) {
        if self.log.is_some() {
            return self.drain_log(deadline);
        }
        // Lend the receiver out for the loop; `drain_pty` needs `&mut self`.
        let Some(from_pty_rx) = self.from_pty_rx.take() else {
            return (false, false, false);
        };
        let result = self.drain_pty(&from_pty_rx, deadline);
        self.from_pty_rx = Some(from_pty_rx);
        result
    }

    fn mark_child_exited(&mut self) {
        #[cfg(native_transport)]
        if let Some(mut native) = self.native.take() {
            native.authority.close();
        }
        self.child_alive = false;
        self.emulator.reset_input_reporting();
        if self.exit_status.is_none() {
            self.exit_status = self
                .session
                .as_mut()
                .and_then(|session| session.try_wait().ok().flatten());
        }
    }

    /// Feed one PTY chunk through native sessions or the plain emulator.
    /// True when a native session revoked what the pane showed.
    fn feed_pty_chunk(&mut self, bytes: &[u8]) -> bool {
        #[cfg(native_transport)]
        if let Some((owner, session)) = self.native.as_mut().zip(self.session.as_ref()) {
            let mut flow = NativeFlow {
                owner,
                session,
                columns: self.cols,
                rows: &mut self.rows,
                outer_rows: self.outer_rows,
                cell_width: self.cell_w,
                cell_height: self.cell_h,
                now: Instant::now(),
            };
            return capability::process_native_chunk(
                &mut self.emulator,
                &self.to_child_tx,
                bytes,
                &mut flow,
            );
        }
        let _ = self.emulator.feed(bytes);
        capability::drain_emulator_replies(&mut self.emulator, &self.to_child_tx);
        false
    }

    fn drain_pty(
        &mut self,
        from_pty_rx: &mpsc::Receiver<std::io::Result<Vec<u8>>>,
        deadline: Option<Instant>,
    ) -> (bool, bool, bool) {
        let mut dirty = false;
        let mut content_changed = false;
        let mut more = false;
        for i in 0..MAX_PTY_DRAIN_PER_PANE {
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                more = true;
                break;
            }
            match from_pty_rx.try_recv() {
                Ok(Ok(bytes)) if bytes.is_empty() => {
                    self.mark_child_exited();
                    return (true, content_changed, false);
                }
                Ok(Ok(bytes)) => {
                    let before = self.snapshot_chunk();
                    let revoked = self.feed_pty_chunk(&bytes);
                    if revoked {
                        dirty = true;
                        content_changed = true;
                        self.selection.clear();
                        self.keyboard_select_mode = false;
                        self.view_scroll = 0;
                    }
                    self.view_scroll = self
                        .view_scroll
                        .min(self.emulator.screen().max_view_scroll());
                    let epoch = self.emulator.screen().content_epoch();
                    let epoch_changed = epoch != self.last_content_epoch;
                    self.last_content_epoch = epoch;
                    content_changed |= epoch_changed;
                    if self.view_scroll == 0 {
                        self.scroll_new_output = false;
                    } else if epoch_changed {
                        self.scroll_new_output = true;
                    }
                    let mid_drag = self.selection.active && self.selection.anchor.is_some();
                    if epoch_changed
                        && !mid_drag
                        && (self.selection.range().is_some() || self.keyboard_select_mode)
                    {
                        self.selection.clear();
                        self.keyboard_select_mode = false;
                    }
                    let attention_before = self.attention.clone();
                    if self.attention.is_some() {
                        if let Some(message) = self.emulator.take_pending_attention() {
                            self.attention = Some(message);
                        } else {
                            // Later PTY output without a new attention OSC means the
                            // agent moved on (issue #184).
                            self.attention = None;
                        }
                    }
                    // Attention is chrome, not grid damage. A no-op byte chunk can
                    // still clear it, and that has to repaint.
                    dirty |= attention_before != self.attention;
                    dirty |= self.visible_after_feed(&before, Instant::now());
                    if i + 1 == MAX_PTY_DRAIN_PER_PANE {
                        more = true;
                    }
                }
                Ok(Err(_)) | Err(mpsc::TryRecvError::Disconnected) => {
                    self.mark_child_exited();
                    return (true, content_changed, false);
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        // PTY read can stay blocked after the child dies; reap so the
        // cascade still runs on the next pump (live wiring).
        if self.child_alive {
            if let Some(status) = self
                .session
                .as_mut()
                .and_then(|session| session.try_wait().ok().flatten())
            {
                self.exit_status = Some(status);
                self.mark_child_exited();
                dirty = true;
            }
        }
        (dirty, content_changed, more)
    }

    /// Apply pane-log frames to the replica emulator. Same
    /// bookkeeping as [`Self::drain_pty`], different source.
    fn drain_log(&mut self, deadline: Option<Instant>) -> (bool, bool, bool) {
        let before_drain = self.snapshot_chunk();
        if self.log_grid.is_empty() {
            self.refresh_log_grid();
        }
        let mut metadata_changed = false;
        let mut dirty = false;
        let mut content_changed = false;
        let mut more = false;
        for i in 0..MAX_PTY_DRAIN_PER_PANE {
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                more = true;
                break;
            }
            let before = self.snapshot_chunk();
            let mut force_redraw = true;
            if let Some(batch) = self.pending_log_batch.as_ref() {
                force_redraw = batch.snapshot_ansi.is_some()
                    || !matches!(
                        batch.events.front().map(|frame| &frame.event),
                        Some(prismattyc_mux::PaneEvent::Output { .. })
                    );
                self.apply_pending_log_unit();
            } else {
                let Some(log) = self.log.as_ref() else {
                    break;
                };
                match log.try_recv() {
                    Ok(LogMessage::RestoreReady {
                        through_seq,
                        restored,
                        reservations,
                    }) => {
                        // The reader publishes this only after assembling and decoding
                        // the complete transfer, before it resumes ordered log replay.
                        let is_current = self
                            .restore_state_seq
                            .is_none_or(|current| through_seq >= current);
                        if is_current {
                            match restored {
                                Ok(mut emulator) => {
                                    emulator.set_retain_alt_history(self.alt_screen_scrollback);
                                    self.emulator = *emulator;
                                    self.restore_state_seq = Some(through_seq);
                                    self.view_scroll = self
                                        .view_scroll
                                        .min(self.emulator.screen().max_view_scroll());
                                    self.selection.clear();
                                    self.keyboard_select_mode = false;
                                    self.scroll_new_output = false;
                                }
                                Err(error) => eprintln!(
                                    "prismattyc-host: pane state could not be restored: {error}"
                                ),
                            }
                        }
                        drop(reservations);
                    }
                    Ok(LogMessage::RestoreReset) => self.restore_state_seq = None,
                    Ok(LogMessage::Batch {
                        snapshot,
                        events,
                        replay_through,
                        reservation,
                        counters,
                    }) => {
                        force_redraw = snapshot.is_some();
                        let snapshot_ansi = snapshot.map(|(cols, rows, bytes)| {
                            let cols = usize::try_from(cols).unwrap_or(self.cols).max(1);
                            let rows = usize::try_from(rows).unwrap_or(self.rows).max(1);
                            if self.emulator.screen().columns() != cols
                                || self.emulator.screen().rows() != rows
                            {
                                self.emulator.resize(cols, rows);
                            }
                            bytes
                        });
                        let event_count = events.len();
                        self.pending_log_batch = Some(PendingLogBatch {
                            snapshot_ansi,
                            snapshot_offset: 0,
                            events: events.into(),
                            event_offset: 0,
                            replay_through,
                            reservation,
                            counters,
                            event_count,
                        });
                    }
                    Ok(LogMessage::Reset) => {
                        // StaleSequence: the retained log was rebuilt. Drop replica
                        // history so a replay from seq 1 does not stack into it.
                        self.emulator = new_emulator(
                            self.cols,
                            self.rows,
                            self.experimental,
                            self.alt_screen_scrollback,
                            self.cell_w,
                            self.cell_h,
                        );
                        self.restore_state_seq = None;
                        self.selection.clear();
                        self.keyboard_select_mode = false;
                        self.view_scroll = 0;
                    }
                    Ok(LogMessage::Ended { reason }) => {
                        self.log_exit_reason = self.log_exit_reason.take().or(reason);
                        self.child_alive = false;
                        return (true, content_changed, false);
                    }
                    Ok(LogMessage::WriteFailed { reason }) => {
                        eprintln!("prismattyc-host: attach write failed: {reason}");
                        self.log_write_notice = Some(attach_log::WRITE_FAILED_TOAST.to_string());
                    }
                    Ok(LogMessage::InputDropped { reason }) => {
                        eprintln!("prismattyc-host: attach keys dropped: {reason}");
                        self.log_write_notice = Some(attach_log::INPUT_DROPPED_TOAST.to_string());
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.child_alive = false;
                        return (true, content_changed, false);
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }
            self.view_scroll = self
                .view_scroll
                .min(self.emulator.screen().max_view_scroll());
            let epoch = self.emulator.screen().content_epoch();
            let epoch_changed = epoch != self.last_content_epoch;
            self.last_content_epoch = epoch;
            content_changed |= epoch_changed;
            metadata_changed |= force_redraw;
            dirty |= force_redraw || self.visible_after_feed(&before, Instant::now());
            if i + 1 == MAX_PTY_DRAIN_PER_PANE {
                more = true;
            }
        }
        let grid_changed = self.refresh_log_grid();
        let screen = self.emulator.screen();
        let history_changed = screen.history_len() != before_drain.history
            || screen.scrolled_lines() != before_drain.scrolled;
        let content_changed = content_changed && (grid_changed || history_changed);
        let other_display_changed = screen.cursor() != before_drain.cursor
            || history_changed
            || self.emulator.cursor_shape() != before_drain.shape
            || self.emulator.cursor_blink() != before_drain.blink
            || self.emulator.cursor_visible() != before_drain.visible
            || image_stamp(self.emulator.images()) != before_drain.images;
        if self.view_scroll == 0 {
            self.scroll_new_output = false;
        } else if content_changed {
            self.scroll_new_output = true;
        }
        let mid_drag = self.selection.active && self.selection.anchor.is_some();
        if content_changed
            && !mid_drag
            && (self.selection.range().is_some() || self.keyboard_select_mode)
        {
            self.selection.clear();
            self.keyboard_select_mode = false;
        }
        (
            metadata_changed || grid_changed || (dirty && other_display_changed),
            content_changed,
            more,
        )
    }

    fn refresh_log_grid(&mut self) -> bool {
        let screen = self.emulator.screen();
        if self.log_grid.len() != screen.rows()
            || self.log_grid.first().map(Vec::len) != Some(screen.columns())
        {
            self.log_grid = (0..screen.rows())
                .map(|row| snapshot_log_row(screen, row, &mut self.log_hyperlinks))
                .collect();
            self.log_hyperlinks.retain(|uri| Arc::strong_count(uri) > 1);
            return true;
        }
        let mut changed = false;
        for row in screen.damage().dirty_rows() {
            let same = screen
                .view_row(row)
                .expect("damage row belongs to screen")
                .enumerate()
                .zip(&self.log_grid[row])
                .all(|((col, cell), cached)| {
                    *cell == cached.cell
                        && cell.combining_marks() == cached.combining
                        && screen.hyperlink_uri_at_view(0, row, col) == cached.hyperlink.as_deref()
                });
            if !same {
                self.log_grid[row] = snapshot_log_row(screen, row, &mut self.log_hyperlinks);
                changed = true;
            }
        }
        if changed {
            self.log_hyperlinks.retain(|uri| Arc::strong_count(uri) > 1);
        }
        changed
    }

    /// Apply at most one 8 KiB piece of snapshot or output data, or one
    /// metadata event. The receiver's byte reservation stays with the batch
    /// until every piece has been consumed.
    fn apply_pending_log_unit(&mut self) {
        const LOG_OUTPUT_QUANTUM: usize = 8 * 1024;
        let Some(mut batch) = self.pending_log_batch.take() else {
            return;
        };
        if let Some(snapshot) = batch.snapshot_ansi.as_ref() {
            let end = batch
                .snapshot_offset
                .saturating_add(LOG_OUTPUT_QUANTUM)
                .min(snapshot.len());
            self.feed_replica(&snapshot[batch.snapshot_offset..end]);
            batch.snapshot_offset = end;
            if end == snapshot.len() {
                batch.snapshot_ansi = None;
            }
        } else if let Some(frame) = batch.events.front() {
            let replay = frame.seq <= batch.replay_through;
            match &frame.event {
                prismattyc_mux::PaneEvent::Output { bytes } if !bytes.is_empty() => {
                    let end = batch
                        .event_offset
                        .saturating_add(LOG_OUTPUT_QUANTUM)
                        .min(bytes.len());
                    self.feed_replica(&bytes[batch.event_offset..end]);
                    batch.event_offset = end;
                    if end == bytes.len() {
                        batch.events.pop_front();
                        batch.event_offset = 0;
                    }
                }
                _ => {
                    let frame = batch.events.pop_front().expect("front event exists");
                    self.apply_log_event(frame.event);
                }
            }
            if replay {
                let _ = self.emulator.take_pending_bell();
                let _ = self.emulator.take_pending_attention();
            }
        }
        if batch.snapshot_ansi.is_none() && batch.events.is_empty() {
            self.policy_superseded_frames = self
                .policy_superseded_frames
                .saturating_add(batch.counters.superseded_frames);
            self.policy_superseded_bytes = self
                .policy_superseded_bytes
                .saturating_add(batch.counters.superseded_bytes);
            self.policy_batches = self.policy_batches.saturating_add(1);
            self.policy_frames = self.policy_frames.saturating_add(batch.event_count);
            drop(batch.reservation);
        } else {
            self.pending_log_batch = Some(batch);
        }
    }

    fn apply_log_event(&mut self, event: prismattyc_mux::PaneEvent) {
        use prismattyc_mux::PaneEvent;
        match event {
            PaneEvent::Output { bytes } => self.feed_replica(&bytes),
            PaneEvent::Resize {
                cols,
                rows,
                cell_px,
                size_owner,
                reflow,
            } => {
                let cols = usize::from(cols).max(1);
                let rows = usize::from(rows).max(1);
                self.size_owner = size_owner;
                self.emulator
                    .set_cell_pixels(cell_px.0.max(1), cell_px.1.max(1));
                if self.emulator.screen().columns() != cols || self.emulator.screen().rows() != rows
                {
                    if reflow {
                        self.emulator.resize(cols, rows);
                    } else {
                        self.emulator.resize_legacy(cols, rows);
                    }
                    self.selection.clear();
                    self.keyboard_select_mode = false;
                    self.view_scroll = 0;
                }
            }
            PaneEvent::SizeOwnerChanged { owner } => self.size_owner = owner,
            PaneEvent::MailDepth { depth } => self.mail_depth = depth,
            PaneEvent::Exited { code, signal } => {
                self.log_exit_reason = Some(match (code, signal) {
                    (_, Some(signal)) => format!("killed by {signal}"),
                    (Some(code), None) => format!("exited {code}"),
                    (None, None) => "exited".into(),
                });
                self.mark_child_exited();
            }
            // Title, Cwd, Status and Attention are all derivable from the
            // Output bytes the replica already applied. Re-applying them
            // would double-count attention.
            PaneEvent::Title { .. }
            | PaneEvent::Cwd { .. }
            | PaneEvent::Status { .. }
            | PaneEvent::Attention { .. } => {}
        }
    }

    fn apply_server_title(&mut self, title: &str, pinned: bool) {
        let trimmed = title.trim();
        self.title = (!trimmed.is_empty()).then(|| trimmed.to_string());
        self.title_pinned = pinned;
    }

    /// Feed replica bytes. Terminal replies (DSR/CPR/DA) are taken so they
    /// cannot accumulate and **dropped**: only the PTY owner answers them
    /// (`docs/architecture.md`).
    fn feed_replica(&mut self, bytes: &[u8]) {
        let _ = self.emulator.feed(bytes);
        let _ = self.emulator.take_pending_replies();
    }

    pub(crate) fn try_send_bytes(
        &self,
        bytes: Vec<u8>,
    ) -> Result<(), mpsc::TrySendError<ChildWrite>> {
        self.to_child_tx.try_send(ChildWrite::bytes(bytes))
    }

    #[cfg(test)]
    pub(crate) fn send_bytes(&self, bytes: Vec<u8>) -> Result<(), mpsc::SendError<ChildWrite>> {
        self.to_child_tx.send(ChildWrite::bytes(bytes))
    }
}

impl MuxRuntime {
    /// Change retention for existing panes and all future/recreated emulators.
    /// Already discarded output cannot be recovered by enabling this policy.
    pub(crate) fn set_alt_screen_scrollback(&mut self, retain: bool) {
        self.alt_screen_scrollback = retain;
        for pane in self.panes.values_mut() {
            pane.alt_screen_scrollback = retain;
            pane.emulator.set_retain_alt_history(retain);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FocusDirection {
    Left,
    Right,
    Up,
    Down,
}

/// Rail-end inset matches pane slots: `window_pad`, no extra floor.
/// Close-glyph air comes from `TAB_CLOSE_INSET`, not a shrunken rail.
pub(crate) fn effective_tab_end_pad(window_pad: usize, stride_px: usize) -> usize {
    window_pad.min(stride_px / 2)
}

/// Unseen/active badge size on the tab strip.
pub(crate) const TAB_BADGE_SIZE: usize = 6;

/// Horizontal centerline shared by the close glyph (y=0, height `bar_h`)
/// and the 6×6 badges.
pub(crate) fn tab_chrome_center_y(bar_h: usize) -> usize {
    bar_h / 2
}

/// Top pixel of a badge so its center sits on `tab_chrome_center_y`.
pub(crate) fn tab_badge_top(bar_h: usize) -> usize {
    tab_chrome_center_y(bar_h).saturating_sub(TAB_BADGE_SIZE / 2)
}

/// Left origin and per-tab slot width inside the window-padded strip.
/// Gaps (`pane_gap`) sit between slots and are not part of any slot.
pub(crate) fn tab_content_origin_and_slot(
    stride_px: usize,
    n: usize,
    window_pad: usize,
    pane_gap: usize,
) -> Option<(usize, usize)> {
    if n == 0 || stride_px == 0 {
        return None;
    }
    let pad = effective_tab_end_pad(window_pad, stride_px);
    let gaps = pane_gap.saturating_mul(n.saturating_sub(1));
    let inner = stride_px
        .saturating_sub(pad.saturating_mul(2))
        .saturating_sub(gaps);
    let slot = inner / n;
    (slot > 0).then_some((pad, slot))
}

pub(crate) fn tab_slot_bounds(
    index: usize,
    n: usize,
    stride_px: usize,
    window_pad: usize,
    pane_gap: usize,
) -> Option<(usize, usize)> {
    let (origin, slot) = tab_content_origin_and_slot(stride_px, n, window_pad, pane_gap)?;
    let right = stride_px.saturating_sub(origin);
    let x0 = origin.saturating_add(index.saturating_mul(slot.saturating_add(pane_gap)));
    if x0 >= right {
        return None;
    }
    let end = if index + 1 == n {
        right
    } else {
        x0.saturating_add(slot).min(right)
    };
    let width = end.saturating_sub(x0);
    (width > 0).then_some((x0, width))
}

/// Pull the close cell in from the slot's right edge. F467 ink ends
/// 3–6px past `cell_w`; 4px left every × flush against the
/// next divider or the window.
pub(crate) const TAB_CLOSE_INSET: usize = 8;

/// Width of one pane handle (chip) on the tab strip: 1.5 cells, so the
/// chips read as targets rather than ticks. The raster and the hit-test
/// share this value.
pub(crate) fn pane_handle_w(cell_w: usize) -> usize {
    cell_w.max(1).saturating_mul(3) / 2
}

/// Left edge of the 1-cell close target inside a tab slot.
/// `None` when the slot cannot hold the cell plus the inset — drop
/// the glyph rather than clip it against the next divider.
pub(crate) fn tab_close_left(x0: usize, width: usize, cell_w: usize) -> Option<usize> {
    tab_close_left_with_inset(x0, width, cell_w, 0)
}

/// Left edge of the close target with pane-local content padding.
///
/// The legacy bearing-safe inset remains the floor for small or zero pane
/// padding; larger pane padding aligns right-side controls with the pane
/// content below.
pub(crate) fn tab_close_left_with_inset(
    x0: usize,
    width: usize,
    cell_w: usize,
    content_inset: usize,
) -> Option<usize> {
    let cell_w = cell_w.max(1);
    let end_inset = TAB_CLOSE_INSET.max(content_inset);
    let need = cell_w.saturating_add(end_inset);
    if width < need {
        return None;
    }
    Some(x0 + width - need)
}

/// One client-local overlay. The server tree stays tiled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FloatPlacement {
    pane: PaneId,
    rect: CellRect,
}

/// Which border of a floating pane a pointer is resizing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FloatEdge {
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// Pixels inside and outside a floating pane's border that start a resize.
pub(crate) const FLOAT_RESIZE_BAND: usize = 6;

/// How often a resize drag may change the PTY. The frame follows every cell;
/// the child is updated on this cadence and again when the button is released.
const FLOAT_PTY_THROTTLE: Duration = Duration::from_millis(50);

/// Edge under `(x, y)` for a slot, or `None` in the body.
///
/// The band is `band` pixels on each side of the border, and it shrinks on a
/// tiny slot so the center stays a move target.
pub(crate) fn float_border_edge(
    x: usize,
    y: usize,
    slot_x: usize,
    slot_y: usize,
    slot_w: usize,
    slot_h: usize,
    band: usize,
) -> Option<FloatEdge> {
    if slot_w == 0 || slot_h == 0 {
        return None;
    }
    let band_x = band.min(slot_w.saturating_sub(1) / 2);
    let band_y = band.min(slot_h.saturating_sub(1) / 2);
    let right = slot_x.saturating_add(slot_w);
    let bottom = slot_y.saturating_add(slot_h);
    let inside = |pos: usize, start: usize, end: usize, band: usize| {
        pos >= start.saturating_sub(band) && pos < end.saturating_add(band)
    };
    if !inside(x, slot_x, right, band_x) || !inside(y, slot_y, bottom, band_y) {
        return None;
    }
    let near = |pos: usize, edge: usize, band: usize| {
        band > 0 && pos >= edge.saturating_sub(band) && pos < edge.saturating_add(band)
    };
    let left = near(x, slot_x, band_x);
    let right_edge = near(x, right, band_x);
    let top = near(y, slot_y, band_y);
    let bottom_edge = near(y, bottom, band_y);
    let horizontal = match (left, right_edge) {
        (true, false) => Some(false),
        (false, true) => Some(true),
        (true, true) => Some(x.saturating_sub(slot_x) > right.saturating_sub(x)),
        (false, false) => None,
    };
    let vertical = match (top, bottom_edge) {
        (true, false) => Some(false),
        (false, true) => Some(true),
        (true, true) => Some(y.saturating_sub(slot_y) > bottom.saturating_sub(y)),
        (false, false) => None,
    };
    match (horizontal, vertical) {
        (Some(false), Some(false)) => Some(FloatEdge::TopLeft),
        (Some(true), Some(false)) => Some(FloatEdge::TopRight),
        (Some(false), Some(true)) => Some(FloatEdge::BottomLeft),
        (Some(true), Some(true)) => Some(FloatEdge::BottomRight),
        (Some(false), None) => Some(FloatEdge::Left),
        (Some(true), None) => Some(FloatEdge::Right),
        (None, Some(false)) => Some(FloatEdge::Top),
        (None, Some(true)) => Some(FloatEdge::Bottom),
        (None, None) => None,
    }
}

/// Move the edges `edge` names by `dcol`/`drow` cells. The opposite edge stays
/// put. The result stays inside `bounds` and at least `min_cols` by `min_rows`.
pub(crate) fn anchored_float_rect(
    origin: CellRect,
    bounds: CellRect,
    min_cols: usize,
    min_rows: usize,
    edge: FloatEdge,
    dcol: isize,
    drow: isize,
) -> CellRect {
    let min_cols = min_cols.max(1).min(bounds.cols.max(1));
    let min_rows = min_rows.max(1).min(bounds.rows.max(1));
    let mut left = origin.col as isize;
    let mut top = origin.row as isize;
    let mut right = left + origin.cols as isize;
    let mut bottom = top + origin.rows as isize;
    let b_left = bounds.col as isize;
    let b_top = bounds.row as isize;
    let b_right = b_left + bounds.cols as isize;
    let b_bottom = b_top + bounds.rows as isize;
    let move_left = matches!(
        edge,
        FloatEdge::Left | FloatEdge::TopLeft | FloatEdge::BottomLeft
    );
    let move_right = matches!(
        edge,
        FloatEdge::Right | FloatEdge::TopRight | FloatEdge::BottomRight
    );
    let move_top = matches!(
        edge,
        FloatEdge::Top | FloatEdge::TopLeft | FloatEdge::TopRight
    );
    let move_bottom = matches!(
        edge,
        FloatEdge::Bottom | FloatEdge::BottomLeft | FloatEdge::BottomRight
    );
    if move_left {
        left += dcol;
    }
    if move_right {
        right += dcol;
    }
    if move_top {
        top += drow;
    }
    if move_bottom {
        bottom += drow;
    }
    if right - left < min_cols as isize {
        if move_left && !move_right {
            left = right - min_cols as isize;
        } else {
            right = left + min_cols as isize;
        }
    }
    if bottom - top < min_rows as isize {
        if move_top && !move_bottom {
            top = bottom - min_rows as isize;
        } else {
            bottom = top + min_rows as isize;
        }
    }
    if left < b_left {
        left = b_left;
        if right - left < min_cols as isize {
            right = (left + min_cols as isize).min(b_right);
        }
    }
    if right > b_right {
        right = b_right;
        if right - left < min_cols as isize {
            left = (right - min_cols as isize).max(b_left);
        }
    }
    if top < b_top {
        top = b_top;
        if bottom - top < min_rows as isize {
            bottom = (top + min_rows as isize).min(b_bottom);
        }
    }
    if bottom > b_bottom {
        bottom = b_bottom;
        if bottom - top < min_rows as isize {
            top = (bottom - min_rows as isize).max(b_top);
        }
    }
    if right - left > (b_right - b_left) {
        left = b_left;
        right = b_right;
    }
    if bottom - top > (b_bottom - b_top) {
        top = b_top;
        bottom = b_bottom;
    }
    CellRect {
        col: left.max(b_left) as usize,
        row: top.max(b_top) as usize,
        cols: (right - left).max(min_cols as isize) as usize,
        rows: (bottom - top).max(min_rows as isize) as usize,
    }
}

/// Pixel drag of one overlay. `origin` is the visible rectangle when the
/// press landed. Later motion is measured from the press, in whole cells.
/// A resize keeps the new rectangle on screen immediately and changes the
/// PTY on [`FLOAT_PTY_THROTTLE`], then once more when the button is released.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FloatDrag {
    gesture: FloatGesture,
    origin: CellRect,
    start_x: usize,
    start_y: usize,
    last_pty: Instant,
    pty_pending: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FloatGesture {
    Move,
    Resize(FloatEdge),
}

/// Domain topology plus one live runtime per pane leaf.
pub(crate) struct MuxRuntime {
    /// Unique per runtime in this process. Pane ids restart at 1 in every
    /// runtime (each Space view), so `(instance, pane)` names a pane.
    instance: u64,
    pub(crate) space_id: Option<String>,
    git_info: crate::git_info::Cache,
    /// Previously focused pane per window, for `focus_last_pane`.
    last_pane: HashMap<WindowId, PaneId>,
    /// Graphite tabs bar as last painted (#104). Hit-testing reads it so a
    /// click lands on the chip the user saw. `None` in classic.
    graphite_bar: Option<crate::graphite::BarLayout>,
    /// Previously selected tab, for `select_last_tab`.
    last_window: Option<WindowId>,
    /// Explicit labels for host tabs, kept out of the shared Domain because
    /// its Window type also represents daemon windows.
    fixed_tab_names: HashMap<WindowId, String>,
    domain: Domain,
    view: ClientView,
    panes: HashMap<PaneId, PaneRuntime>,
    rects: Vec<(PaneId, CellRect)>,
    cols: usize,
    rows: usize,
    geom: HostGeom,
    experimental: Experimental,
    alt_screen_scrollback: bool,
    wake: Option<Wake>,
    /// Connect and promote pmuxd panes off the main thread (render thread plan
    /// PR 7). On unless `PRISMATTYC_ASYNC_PANE_CONNECT=0` opts out.
    async_connect: bool,
    /// Panes that rang BEL since the last [`Self::take_pending_bells`].
    pending_bells: Vec<PaneId>,
    /// Last pane visited by a budgeted drain; each turn starts after it.
    drain_cursor: Option<u64>,
    hidden_drain_cursor: Option<u64>,
    color_query_palette: ColorQueryPalette,
    /// Panes that emitted attention since the last [`Self::take_pending_attentions`].
    pending_attentions: Vec<(PaneId, String)>,
    /// Log-backed writer-death toasts since the last [`Self::take_pending_toasts`].
    pending_toasts: Vec<(PaneId, String)>,
    /// Cleanly exited attached sessions whose panes were closed during drain.
    exited_attach_sessions: Vec<(PaneId, String, String)>,
    /// Client-local zoom (mux architecture: a view projection, never a topology
    /// mutation). While set, the pane takes the whole window of the tab that
    /// owns it and its siblings keep their PTY sizes untouched in the tree.
    zoomed: Option<PaneId>,
    /// Client-local overlay for one pane. The server tree stays tiled.
    /// Siblings reflow, and this pane is drawn at `rect`.
    floated: Option<FloatPlacement>,
    /// Armed while the pointer is dragging the overlay.
    float_drag: Option<FloatDrag>,
    /// Space whose saved overlay was applied. A later layout refresh for the
    /// same space does not pull the pane back.
    float_restored_space: Option<String>,
}

impl MuxRuntime {
    #[cfg(test)]
    pub(crate) fn spawn(
        program: &str,
        child_args: &[String],
        cols: usize,
        rows: usize,
    ) -> Result<Self> {
        Self::spawn_with_geom(
            program,
            child_args,
            cols,
            rows,
            HostGeom::tight(1, 1),
            false,
            false,
            None,
        )
    }

    #[cfg(all(test, unix))]
    pub(crate) fn spawn_with_wake(
        program: &str,
        child_args: &[String],
        cols: usize,
        rows: usize,
        wake: Wake,
    ) -> Result<Self> {
        Self::spawn_with_geom(
            program,
            child_args,
            cols,
            rows,
            HostGeom::tight(1, 1),
            false,
            false,
            Some(wake),
        )
    }

    #[cfg(test)]
    pub(crate) fn spawn_experimental(
        program: &str,
        child_args: &[String],
        cols: usize,
        rows: usize,
    ) -> Result<Self> {
        Self::spawn_with_geom(
            program,
            child_args,
            cols,
            rows,
            HostGeom::tight(1, 1),
            true,
            false,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spawn_with_geom(
        program: &str,
        child_args: &[String],
        cols: usize,
        rows: usize,
        geom: HostGeom,
        experimental: impl Into<Experimental>,
        alt_screen_scrollback: bool,
        wake: Option<Wake>,
    ) -> Result<Self> {
        let experimental = experimental.into();
        let mut domain = Domain::bootstrap("default")?;
        let session = domain.sessions().next().context("bootstrap session")?.id;
        let window = domain
            .session(session)
            .and_then(|session| session.windows.first().copied())
            .context("bootstrap window")?;
        let pane = domain
            .window(window)
            .and_then(|window| window.layout.panes().first().copied())
            .context("bootstrap pane")?;
        let async_connect = attach_log::async_connect_requested();
        let client = domain.mint_client()?;
        let view = ClientView::attach_session(&domain, client, session);
        let rects = rects_for(&domain, window, cols, rows, geom, None, None)?;
        let root_rect = rects
            .iter()
            .find_map(|(id, rect)| (*id == pane).then_some(*rect))
            .context("root pane missing from geometry")?;
        let (pty_cols, pty_rows) = geom.content_cells(root_rect);
        let runtime = PaneRuntime::spawn(
            pane,
            program,
            child_args,
            pty_cols,
            pty_rows,
            None,
            experimental,
            alt_screen_scrollback,
            wake.clone(),
            geom.cell_w,
            geom.cell_h,
            None,
            async_connect,
        )?;
        let mut panes = HashMap::new();
        panes.insert(pane, runtime);
        Ok(Self {
            instance: next_runtime_instance(),
            space_id: None,
            git_info: Default::default(),
            domain,
            view,
            panes,
            rects,
            cols,
            rows,
            geom,
            experimental,
            alt_screen_scrollback,
            wake,
            async_connect,
            pending_bells: Vec::new(),
            drain_cursor: None,
            hidden_drain_cursor: None,
            color_query_palette: ColorQueryPalette::default(),
            pending_attentions: Vec::new(),
            pending_toasts: Vec::new(),
            exited_attach_sessions: Vec::new(),
            last_pane: HashMap::new(),
            graphite_bar: None,
            last_window: None,
            fixed_tab_names: HashMap::new(),
            zoomed: None,
            floated: None,
            float_drag: None,
            float_restored_space: None,
        })
    }

    pub(crate) fn empty_view(&self) -> Result<Self> {
        Self::spawn_with_geom(
            EMPTY_SPACE_PROGRAM,
            &[] as &[String],
            self.cols,
            self.rows,
            self.geom,
            self.experimental,
            self.alt_screen_scrollback,
            self.wake.clone(),
        )
    }

    pub(crate) const fn geom(&self) -> HostGeom {
        self.geom
    }

    pub(crate) fn active_window(&self) -> WindowId {
        self.view
            .window
            .or_else(|| {
                self.view.session.and_then(|session| {
                    self.domain
                        .session(session)
                        .and_then(|session| session.windows.first().copied())
                })
            })
            .expect("live mux always has an active window")
    }

    fn session_id(&self) -> SessionId {
        self.view.session.expect("live mux always has a session")
    }

    pub(crate) fn pane_window(&self, pane: PaneId) -> Option<WindowId> {
        self.domain.pane_owner(pane)
    }

    pub(crate) fn domain_pane_count(&self, window: WindowId) -> Option<usize> {
        self.domain
            .window(window)
            .map(|win| win.layout.pane_count())
    }

    pub(crate) fn window_layout(&self, window: WindowId) -> Option<PaneLayout> {
        self.domain.window(window).map(|win| win.layout.clone())
    }

    /// Replace `window`'s split tree when it names exactly the panes already
    /// in that window. `Ok(false)` leaves the tree alone (unknown pane, extra
    /// pane, or the ratios do not fit). The active window is refit; a
    /// background window is applied the next time it is selected.
    pub(crate) fn install_window_layout(
        &mut self,
        window: WindowId,
        layout: PaneLayout,
    ) -> Result<bool> {
        let Some(current) = self.domain.window(window).map(|win| win.layout.clone()) else {
            return Ok(false);
        };
        let have = current.panes();
        let want = layout.panes();
        if have.len() != want.len()
            || want.iter().any(|pane| !have.contains(pane))
            || have.iter().any(|pane| !want.contains(pane))
        {
            return Ok(false);
        }
        let bounds = CellRect {
            col: 0,
            row: 0,
            cols: self.cols,
            rows: self.rows,
        };
        if layout_to_rects(&layout, bounds, self.geom.min_cols(), self.geom.min_rows()).is_err() {
            return Ok(false);
        }
        self.domain
            .set_layout(window, layout)
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        if self.view.window == Some(window) {
            match self.window_rects(window) {
                Ok(rects) => {
                    if let Err(error) = self.apply_rects(rects, self.geom) {
                        let _ = self.domain.set_layout(window, current);
                        return Err(error);
                    }
                }
                Err(_) => {
                    let _ = self.domain.set_layout(window, current);
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    pub(crate) fn tab_layouts(&self) -> Vec<(String, String)> {
        self.window_ids()
            .iter()
            .filter_map(|id| self.domain.window(*id))
            .map(|window| (window.title.clone(), format!("{:?}", window.layout)))
            .collect()
    }

    pub(crate) fn window_ids(&self) -> Vec<WindowId> {
        self.domain
            .session(self.session_id())
            .map(|session| session.windows.clone())
            .unwrap_or_default()
    }

    pub(crate) fn tab_count(&self) -> usize {
        self.window_ids().len()
    }

    /// Legacy auto-mode predicate retained for geometry tests.
    #[allow(dead_code)]
    pub(crate) fn tab_strip_needed(&self) -> bool {
        self.tab_count() > 1
            || self.window_ids().iter().any(|window| {
                self.domain
                    .window(*window)
                    .is_some_and(|win| win.layout.pane_count() > 1)
            })
    }

    /// Every tab in strip order: title and its panes in layout order.
    pub(crate) fn tab_panes(&self) -> Vec<(String, Vec<PaneId>)> {
        self.window_ids()
            .into_iter()
            .filter_map(|window| {
                let win = self.domain.window(window)?;
                Some((win.title.clone(), win.layout.panes()))
            })
            .collect()
    }

    fn lookup_cwd(pid: u32, cached_cwd: Option<&HashMap<u32, PathBuf>>) -> Option<PathBuf> {
        match cached_cwd {
            Some(cached) => cached.get(&pid).cloned(),
            None => prismattyc_mux::procinfo::cwd_of(pid),
        }
    }

    /// Directory for an attached pane's git label. The daemon child's cached
    /// cwd wins. A cache that does not contain that pid does not call `cwd_of`.
    fn attached_git_cwd(
        child_pid: Option<u32>,
        cached_cwd: Option<&HashMap<u32, PathBuf>>,
        emulator_cwd: Option<&Path>,
        spawn_cwd: Option<&Path>,
    ) -> Option<PathBuf> {
        child_pid
            .and_then(|pid| Self::lookup_cwd(pid, cached_cwd))
            .or_else(|| emulator_cwd.map(Path::to_path_buf))
            .or_else(|| spawn_cwd.map(Path::to_path_buf))
    }

    pub(crate) fn refresh_git_info(
        &mut self,
        snapshot: Option<&prismattyc_mux::Snapshot>,
        cached_cwd: Option<&HashMap<u32, PathBuf>>,
    ) -> bool {
        let targets = self
            .panes
            .iter()
            .filter_map(|(id, pane)| {
                let cwd = if let Some(remote_id) = self.remote_pane_id(*id) {
                    let remote = snapshot?
                        .sessions
                        .iter()
                        .flat_map(|s| &s.windows)
                        .flat_map(|w| &w.panes)
                        .find(|p| p.id == remote_id)?;
                    Self::attached_git_cwd(
                        remote.child_pid,
                        cached_cwd,
                        pane.emulator.cwd(),
                        remote.spawn.as_ref().and_then(|spawn| spawn.cwd.as_deref()),
                    )
                } else if let Some(path) = pane.emulator.cwd().filter(|path| path.is_absolute()) {
                    Some(path.to_path_buf())
                } else {
                    pane.child_pid()
                        .and_then(|pid| Self::lookup_cwd(pid, cached_cwd))
                }?;
                Some((*id, cwd))
            })
            .collect();
        self.git_info.poll(targets)
    }

    pub(crate) fn tab_git_labels(&self) -> Vec<Option<String>> {
        self.window_ids()
            .iter()
            .map(|window| {
                self.view
                    .focused_pane(*window)
                    .and_then(|id| self.git_info.label(id))
                    .map(str::to_string)
            })
            .collect()
    }

    pub(crate) fn local_terminal_rows(
        &self,
    ) -> Vec<(PaneId, String, Option<PathBuf>, Option<u32>)> {
        self.tab_panes()
            .into_iter()
            .flat_map(|(title, panes)| {
                panes.into_iter().filter_map(move |id| {
                    let pane = self.panes.get(&id)?;
                    Some((
                        id,
                        pane.attach_name
                            .clone()
                            .or_else(|| pane.title.clone())
                            .unwrap_or_else(|| {
                                if pane.keep_local {
                                    "Blank terminal".into()
                                } else {
                                    title.clone()
                                }
                            }),
                        pane.cwd_for_split(),
                        pane.child_pid(),
                    ))
                })
            })
            .collect()
    }

    /// Move the PTY runtime, including scrollback, into another view in this window.
    pub(crate) fn transfer_local(&mut self, target: &mut Self, pane: PaneId) -> Result<PaneId> {
        anyhow::ensure!(
            self.is_retained_local_terminal(pane),
            "not a blank terminal"
        );
        let window = self.pane_window(pane).context("pane has no tab")?;
        let tab_index = self
            .window_ids()
            .iter()
            .position(|id| *id == window)
            .unwrap();
        self.select_tab(tab_index)?;
        self.focus(pane);
        let empty_target = target.pane_count() == 1
            && target.is_placeholder(target.focused_id())
            && target.attach_session_of(target.focused_id()).is_none();
        if !empty_target {
            target.new_tab(EMPTY_SPACE_PROGRAM, &[])?;
        }
        let destination = target.focused_id();
        let old_domain = self.domain.clone();
        let old_view = self.view.clone();
        let old_rects = self.rects.clone();
        let runtime = self
            .panes
            .remove(&pane)
            .context("blank terminal disappeared")?;
        let result = if self.active_pane_count() > 1 {
            self.close_pane(pane)
        } else if self.tab_count() > 1 {
            self.close_tab().map(|_| ())
        } else {
            Ok(())
        };
        if let Err(error) = result {
            self.domain = old_domain;
            self.view = old_view;
            self.rects = old_rects;
            self.panes.insert(pane, runtime);
            if !empty_target {
                let _ = target.close_tab();
            }
            return Err(error);
        }
        let placeholder = target
            .panes
            .insert(destination, runtime)
            .expect("empty destination");
        if self.domain.pane(pane).is_some() {
            self.panes.insert(pane, placeholder);
            self.domain.rename_window(window, "Empty Space")?;
        }
        target
            .domain
            .rename_window(target.active_window(), "Terminal")?;
        Ok(destination)
    }

    /// Per-tab pane mail depths in [`Self::tab_infos`] order (issue #113):
    /// one entry per layout pane, so the sidebar tree can badge panes.
    pub(crate) fn tab_pane_mail(&self) -> Vec<Vec<u32>> {
        self.window_ids()
            .into_iter()
            .map(|window| {
                self.domain
                    .window(window)
                    .map(|win| win.layout.panes())
                    .unwrap_or_default()
                    .iter()
                    .map(|pane| {
                        self.panes
                            .get(pane)
                            .map(|runtime| runtime.mail_depth)
                            .unwrap_or(0)
                    })
                    .collect()
            })
            .collect()
    }

    /// Per-pane agent-attention flags, aligned with [`Self::tab_pane_mail`].
    pub(crate) fn tab_pane_attention(&self) -> Vec<Vec<bool>> {
        self.window_ids()
            .into_iter()
            .map(|window| {
                self.domain
                    .window(window)
                    .map(|win| win.layout.panes())
                    .unwrap_or_default()
                    .iter()
                    .map(|pane| {
                        self.panes
                            .get(pane)
                            .is_some_and(|runtime| runtime.attention.is_some())
                    })
                    .collect()
            })
            .collect()
    }

    /// Panes with agent attention in tab order, then layout pane order.
    pub(crate) fn attention_panes_in_order(&self) -> Vec<PaneId> {
        let mut out = Vec::new();
        for window in self.window_ids() {
            let panes = self
                .domain
                .window(window)
                .map(|win| win.layout.panes())
                .unwrap_or_default();
            for pane in panes {
                if self
                    .panes
                    .get(&pane)
                    .is_some_and(|runtime| runtime.attention.is_some())
                {
                    out.push(pane);
                }
            }
        }
        out
    }

    /// Focus the next pane that needs attention, wrapping after the current
    /// focus. Returns false when none need attention.
    pub(crate) fn focus_next_attention_pane(&mut self) -> bool {
        let order = self.attention_panes_in_order();
        let Some(next) = order
            .iter()
            .position(|pane| *pane == self.focused_id())
            .and_then(|index| order.get(index + 1).or(order.first()))
            .or(order.first())
        else {
            return false;
        };
        self.focus(*next)
    }

    pub(crate) fn tab_infos(&self) -> Vec<TabInfo> {
        let active = self.active_window();
        self.window_ids()
            .into_iter()
            .map(|window| {
                let title = self
                    .domain
                    .window(window)
                    .map(|win| win.title.clone())
                    .unwrap_or_default();
                let panes = self
                    .domain
                    .window(window)
                    .map(|win| win.layout.panes())
                    .unwrap_or_default();
                let unseen = panes.iter().any(|pane| {
                    self.panes
                        .get(pane)
                        .is_some_and(|runtime| runtime.unseen_output)
                });
                let active_output = panes.iter().any(|pane| {
                    self.panes
                        .get(pane)
                        .is_some_and(|runtime| runtime.is_active())
                });
                let attention = panes.iter().any(|pane| {
                    self.panes
                        .get(pane)
                        .is_some_and(|runtime| runtime.attention.is_some())
                });
                let git = self
                    .view
                    .focused_pane(window)
                    .and_then(|id| self.git_info.label(id));
                TabInfo {
                    window: Some(window),
                    title,
                    fixed_name: self.fixed_tab_names.get(&window).cloned(),
                    selected: window == active,
                    unseen,
                    active: active_output,
                    attention,
                    zoomed: self.zoomed.is_some_and(|zoomed| panes.contains(&zoomed)),
                    handles: if panes.len() > 1 { panes.len() } else { 0 },
                    focused_handle: (panes.len() > 1 && window == active)
                        .then(|| panes.iter().position(|pane| *pane == self.focused_id()))
                        .flatten(),
                    handle_titles: if panes.len() > 1 {
                        panes
                            .iter()
                            .enumerate()
                            .map(|(index, pane)| {
                                self.panes
                                    .get(pane)
                                    .and_then(|runtime| {
                                        runtime
                                            .attach_name
                                            .clone()
                                            .or_else(|| runtime.title.clone())
                                            .or_else(|| runtime.attach_session.clone())
                                    })
                                    .unwrap_or_else(|| format!("pane {}", index + 1))
                            })
                            .collect()
                    } else {
                        Vec::new()
                    },
                    handle_active: if panes.len() > 1 {
                        panes
                            .iter()
                            .map(|pane| {
                                self.panes
                                    .get(pane)
                                    .is_some_and(|runtime| runtime.is_active())
                            })
                            .collect()
                    } else {
                        Vec::new()
                    },
                    git_label: git.map(str::to_string),
                    pane_title: {
                        let focused = if panes.len() == 1 {
                            Some(panes[0])
                        } else if window == active {
                            Some(self.focused_id())
                        } else {
                            None
                        };
                        focused.and_then(|pane| {
                            self.panes.get(&pane).and_then(|runtime| {
                                runtime
                                    .attach_name
                                    .clone()
                                    .or_else(|| runtime.title.clone())
                            })
                        })
                    },
                }
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn set_geom(&mut self, geom: HostGeom) -> Result<()> {
        self.resize_with_geom(self.cols, self.rows, geom)
    }

    pub(crate) fn split_focused(
        &mut self,
        program: &str,
        child_args: &[String],
        axis: Axis,
        ratio: f64,
    ) -> Result<PaneId> {
        self.split_focused_in(program, child_args, axis, ratio, None)
    }

    /// Split the focused pane, starting the new pane in `cwd`, or in the
    /// focused pane's directory when `cwd` is `None`.
    pub(crate) fn split_focused_in(
        &mut self,
        program: &str,
        child_args: &[String],
        axis: Axis,
        ratio: f64,
        cwd: Option<&Path>,
    ) -> Result<PaneId> {
        self.unzoom()?;
        let prior = self.focused_id();
        let inherit_cwd = match cwd {
            Some(cwd) => Some(cwd.to_path_buf()),
            None => self.panes.get(&prior).and_then(PaneRuntime::cwd_for_split),
        };
        let prior_rects = self.rects.clone();
        let pane = self.domain.split_pane(
            self.active_window(),
            prior,
            axis,
            ratio,
            Some((
                self.cols,
                self.rows,
                self.geom.min_cols(),
                self.geom.min_rows(),
            )),
        )?;
        let rects = match self.window_rects(self.active_window()) {
            Ok(rects) => rects,
            Err(error) => {
                let _ = self.domain.close_pane(self.active_window(), pane, prior);
                return Err(error);
            }
        };
        let Some(rect) = rects
            .iter()
            .find_map(|(id, rect)| (*id == pane).then_some(*rect))
        else {
            let _ = self.domain.close_pane(self.active_window(), pane, prior);
            anyhow::bail!("new pane missing from geometry");
        };
        let (pty_cols, pty_rows) = self.geom.content_cells(rect);
        let runtime = match PaneRuntime::spawn(
            pane,
            program,
            child_args,
            pty_cols,
            pty_rows,
            inherit_cwd.as_deref(),
            self.experimental,
            self.alt_screen_scrollback,
            self.wake.clone(),
            self.geom.cell_w,
            self.geom.cell_h,
            self.space_id.as_deref(),
            self.async_connect,
        ) {
            Ok(runtime) => runtime,
            Err(error) => {
                let _ = self.domain.close_pane(self.active_window(), pane, prior);
                return Err(error);
            }
        };
        self.panes.insert(pane, runtime);
        self.view.set_focused_pane(self.active_window(), pane);
        if let Err(error) = self.apply_rects(rects, self.geom) {
            self.panes.remove(&pane);
            let rollback = self.domain.close_pane(self.active_window(), pane, prior);
            self.view.set_focused_pane(self.active_window(), prior);
            self.rects = prior_rects;
            if let Err(rollback_error) = rollback {
                return Err(error.context(format!(
                    "also failed to roll back pane {pane}: {rollback_error}"
                )));
            }
            return Err(error);
        }
        // Recorded only after the whole split (domain, focus, rects) held, so
        // a rolled-back split leaves the last-pane history untouched.
        self.last_pane.insert(self.active_window(), prior);
        Ok(pane)
    }

    /// Spawn until the active window has `count` panes, then retile them as an
    /// even-width horizontal row.
    pub(crate) fn ensure_even_columns(
        &mut self,
        program: &str,
        child_args: &[String],
        count: usize,
    ) -> Result<bool> {
        anyhow::ensure!(count >= 1, "column count must be at least 1");
        self.unzoom()?;
        while self.active_pane_count() < count {
            self.split_focused(program, child_args, Axis::Horizontal, 0.5)?;
        }
        let window = self.active_window();
        let ids = self
            .domain
            .window(window)
            .map(|win| win.layout.panes())
            .unwrap_or_default();
        let new_layout = even_horizontal_row(&ids).map_err(|e| anyhow::anyhow!("{e}"))?;
        self.domain
            .set_layout(window, new_layout)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let rects = self.window_rects(window)?;
        self.apply_rects(rects, self.geom)?;
        Ok(true)
    }

    /// Spawn until four panes, then retile as a 2×2 (or two even rows if more).
    pub(crate) fn ensure_even_quadrants(
        &mut self,
        program: &str,
        child_args: &[String],
    ) -> Result<bool> {
        self.unzoom()?;
        while self.active_pane_count() < 4 {
            self.split_focused(program, child_args, Axis::Horizontal, 0.5)?;
        }
        let window = self.active_window();
        let ids = self
            .domain
            .window(window)
            .map(|win| win.layout.panes())
            .unwrap_or_default();
        let new_layout = even_two_row_grid(&ids).map_err(|e| anyhow::anyhow!("{e}"))?;
        self.domain
            .set_layout(window, new_layout)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let rects = self.window_rects(window)?;
        self.apply_rects(rects, self.geom)?;
        Ok(true)
    }

    /// Pane ids in the selected tab, layout order.
    pub(crate) fn active_pane_ids(&self) -> Vec<PaneId> {
        self.tab_panes()
            .into_iter()
            .nth(self.selected_tab_index())
            .map(|(_, panes)| panes)
            .unwrap_or_default()
    }

    /// Mark panes spawned since `before` as attached to `session_id`.
    pub(crate) fn register_new_active_attaches(&mut self, before: &[PaneId], session_id: &str) {
        let before: HashSet<PaneId> = before.iter().copied().collect();
        for pane in self.active_pane_ids() {
            if !before.contains(&pane) {
                self.mark_attach_session(pane, session_id.to_string(), session_id.to_string());
            }
        }
    }

    /// Retile the active tab's existing panes. Never spawns or closes a pane.
    /// Unzooms first, except `Single` with more than one pane (no-op; zoom
    /// stays). A retile that cannot satisfy minima leaves the layout
    /// unchanged.
    pub(crate) fn apply_preset(&mut self, preset: LayoutPreset) -> Result<PresetOutcome> {
        let n = self.active_pane_count();
        if preset == LayoutPreset::Single {
            if n > 1 {
                return Ok(PresetOutcome::Unchanged("preset single needs one pane"));
            }
            self.unzoom()?;
            return Ok(PresetOutcome::Applied);
        }
        self.unzoom()?;
        let window = self.active_window();
        let ids = self
            .domain
            .window(window)
            .map(|win| win.layout.panes())
            .unwrap_or_default();
        let focused = self.focused_id();
        let new_layout = match preset {
            LayoutPreset::Single => unreachable!("handled above"),
            LayoutPreset::SplitH => {
                even_horizontal_row(&ids).map_err(|e| anyhow::anyhow!("{e}"))?
            }
            LayoutPreset::SplitV => {
                even_vertical_column(&ids).map_err(|e| anyhow::anyhow!("{e}"))?
            }
            LayoutPreset::Grid => even_two_row_grid(&ids).map_err(|e| anyhow::anyhow!("{e}"))?,
            LayoutPreset::MainVertical => {
                apply_arrangement(Arrangement::MainVertical, &ids, Some(focused))
                    .map_err(|e| anyhow::anyhow!("{e}"))?
            }
            LayoutPreset::MainHorizontal => {
                apply_arrangement(Arrangement::MainHorizontal, &ids, Some(focused))
                    .map_err(|e| anyhow::anyhow!("{e}"))?
            }
        };
        let prior_layout = self
            .domain
            .window(window)
            .context("mux window missing")?
            .layout
            .clone();
        let bounds = CellRect {
            col: 0,
            row: 0,
            cols: self.cols,
            rows: self.rows,
        };
        let rects = match layout_to_rects(
            &new_layout,
            bounds,
            self.geom.min_cols(),
            self.geom.min_rows(),
        ) {
            Ok(rects) => rects,
            Err(error) => return Err(anyhow::anyhow!("{error}")),
        };
        self.domain
            .set_layout(window, new_layout)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let prior_rects = self.rects.clone();
        if let Err(error) = self.apply_rects(rects, self.geom) {
            let rollback = self
                .domain
                .set_layout(window, prior_layout)
                .map_err(|e| anyhow::anyhow!("{e}"));
            self.rects = prior_rects;
            if let Err(rollback_error) = rollback {
                return Err(
                    error.context(format!("also failed to roll back layout: {rollback_error}"))
                );
            }
            return Err(error);
        }
        Ok(PresetOutcome::Applied)
    }

    /// Arrange the active tab as single, side-by-side split, or 2×2 grid
    /// (issue #107). Growing spawns empty shells to fill the target with
    /// focus unchanged; shrinking never closes panes, it zooms the focused
    /// pane. Callers that spawn owned Space panes must pre-spawn those
    /// first; this only spawns local shells.
    pub(crate) fn arrange(
        &mut self,
        target: ArrangeTarget,
        program: &str,
        child_args: &[String],
    ) -> Result<ArrangeOutcome> {
        let focused = self.focused_id();
        let n = self.active_pane_count();
        let capacity = target.capacity();
        if n < capacity {
            match target {
                ArrangeTarget::Single => {
                    unreachable!("single capacity holds one pane; growing is impossible")
                }
                ArrangeTarget::Split => {
                    self.ensure_even_columns(program, child_args, 2)?;
                }
                ArrangeTarget::Grid => {
                    self.ensure_even_quadrants(program, child_args)?;
                }
            }
            self.focus(focused);
            return Ok(ArrangeOutcome::Applied {
                spawned: capacity - n,
            });
        }
        if n == capacity {
            match target {
                ArrangeTarget::Single => {
                    self.apply_preset(LayoutPreset::Single)?;
                }
                ArrangeTarget::Split => {
                    self.ensure_even_columns(program, child_args, 2)?;
                }
                ArrangeTarget::Grid => {
                    self.ensure_even_quadrants(program, child_args)?;
                }
            }
            return Ok(ArrangeOutcome::Applied { spawned: 0 });
        }
        if self.zoomed_here() == Some(focused) {
            return Ok(ArrangeOutcome::Unchanged);
        }
        self.set_zoom(Some(focused))?;
        let total = self.active_pane_count();
        Ok(ArrangeOutcome::Zoomed {
            total,
            hidden: total.saturating_sub(1),
        })
    }

    /// Toggle the client-local zoom of the focused pane. Zoom is a
    /// view projection: the split tree stays as it is, the focused pane
    /// takes the whole tab, and hidden siblings keep their PTY geometry.
    /// Returns `Ok(false)` when the tab has a single pane.
    /// Zooming the floated pane docks it. The two views do not stack.
    pub(crate) fn toggle_zoom(&mut self) -> Result<bool> {
        if self.zoomed_here().is_some() {
            return self.set_zoom(None);
        }
        if self.floated_here() == Some(self.focused_id()) {
            return self.dock_float();
        }
        if self.active_pane_count() < 2 {
            return Ok(false);
        }
        self.set_zoom(Some(self.focused_id()))
    }

    #[cfg(test)]
    pub(crate) fn zoomed_pane(&self) -> Option<PaneId> {
        self.zoomed
    }

    /// True while the active tab shows a zoomed pane.
    pub(crate) fn is_zoomed(&self) -> bool {
        self.zoomed_here().is_some()
    }

    /// The Arrange target the active tab shows now, for the sidebar's
    /// selected button (issue #162). A zoom counts as Single.
    pub(crate) fn current_arrange(&self) -> Option<ArrangeTarget> {
        if self.zoomed_here().is_some() {
            return Some(ArrangeTarget::Single);
        }
        arrange_shape(&self.domain.window(self.active_window())?.layout)
    }

    /// The zoomed pane when it lives in the active tab. Zoom on another
    /// tab is left alone by edits made here.
    fn zoomed_here(&self) -> Option<PaneId> {
        self.zoomed.filter(|zoomed| {
            self.domain
                .window(self.active_window())
                .is_some_and(|window| window.layout.contains_pane(*zoomed))
        })
    }

    #[cfg(test)]
    fn active_layout(&self) -> PaneLayout {
        self.domain
            .window(self.active_window())
            .expect("active window")
            .layout
            .clone()
    }

    pub(crate) fn selected_tab_index(&self) -> usize {
        let active = self.active_window();
        self.window_ids()
            .iter()
            .position(|window| *window == active)
            .unwrap_or(0)
    }

    /// Select `tab_index` (out of range → 0) and focus `pane` if it is on
    /// that tab. Always unzooms.
    pub(crate) fn seed_tab_and_focus(
        &mut self,
        tab_index: usize,
        pane: Option<PaneId>,
    ) -> Result<()> {
        let n = self.tab_count();
        let tab = if n == 0 {
            0
        } else if tab_index < n {
            tab_index
        } else {
            0
        };
        let _ = self.select_tab(tab)?;
        if let Some(pane) = pane {
            let _ = self.focus(pane);
        }
        if self.zoomed.is_some() {
            self.set_zoom(None)?;
        }
        Ok(())
    }

    fn set_zoom(&mut self, zoomed: Option<PaneId>) -> Result<bool> {
        let prior_zoom = self.zoomed;
        let prior_float = self.floated;
        let prior_drag = self.float_drag;
        self.zoomed = zoomed;
        if zoomed.is_some() {
            self.floated = None;
            self.float_drag = None;
        }
        let applied = self
            .window_rects(self.active_window())
            .and_then(|rects| self.apply_rects(rects, self.geom));
        if let Err(error) = applied {
            self.zoomed = prior_zoom;
            self.floated = prior_float;
            self.float_drag = prior_drag;
            return Err(error);
        }
        Ok(true)
    }

    /// Lift `pane` into a client overlay at `rect` and reflow the tile.
    /// Clears zoom. `Ok(false)` when `pane` is not on the active tab.
    /// The placement is rolled back when the rectangles cannot be applied.
    pub(crate) fn float_pane(&mut self, pane: PaneId, rect: CellRect) -> Result<bool> {
        let on_tab = self
            .domain
            .window(self.active_window())
            .is_some_and(|window| window.layout.contains_pane(pane));
        if !on_tab || !self.panes.contains_key(&pane) {
            return Ok(false);
        }
        let prior_zoom = self.zoomed;
        let prior_float = self.floated;
        self.zoomed = None;
        self.floated = Some(FloatPlacement { pane, rect });
        let applied = self
            .window_rects(self.active_window())
            .and_then(|rects| self.apply_rects(rects, self.geom));
        if let Err(error) = applied {
            self.zoomed = prior_zoom;
            self.floated = prior_float;
            return Err(error);
        }
        Ok(true)
    }

    /// The floated pane when it is on the active tab.
    pub(crate) fn floated_pane(&self) -> Option<PaneId> {
        self.floated_here()
    }

    /// Float `pane`, or dock it when it is already the overlay.
    /// A tab with one pane stays tiled. `Ok(false)` when `pane` cannot float.
    pub(crate) fn toggle_float(&mut self, pane: PaneId) -> Result<bool> {
        if self.floated_here() == Some(pane) {
            return self.dock_float();
        }
        if self.active_pane_count() < 2 {
            return Ok(false);
        }
        let rect = CellRect {
            col: self.cols / 8,
            row: self.rows / 6,
            cols: (self.cols / 2).max(1),
            rows: (self.rows / 3).max(1),
        };
        self.float_pane(pane, rect)
    }

    /// Move the overlay to `col`, `row`. The size stays. `Ok(false)` when
    /// nothing is floating. The stored place is the visible rectangle, so a
    /// request past the window edge is kept inside it.
    pub(crate) fn move_float(&mut self, col: usize, row: usize) -> Result<bool> {
        let Some(prior) = self.floated else {
            return Ok(false);
        };
        self.floated = Some(FloatPlacement {
            pane: prior.pane,
            rect: CellRect {
                col,
                row,
                cols: prior.rect.cols,
                rows: prior.rect.rows,
            },
        });
        let applied = self
            .window_rects(self.active_window())
            .and_then(|rects| self.apply_rects(rects, self.geom));
        if let Err(error) = applied {
            self.floated = Some(prior);
            return Err(error);
        }
        let visible = self
            .rects
            .iter()
            .rev()
            .find_map(|(pane, rect)| (*pane == prior.pane).then_some(*rect));
        if let Some(rect) = visible {
            self.floated = Some(FloatPlacement {
                pane: prior.pane,
                rect,
            });
        }
        Ok(true)
    }

    /// The resize edge under `(x, y)`, including the band just outside the slot.
    pub(crate) fn float_edge_at(&self, x: usize, y: usize) -> Option<FloatEdge> {
        let pane = self.floated_here()?;
        let (_, rect) = self.rects.iter().find(|(id, _)| *id == pane)?;
        let (sx, sy, sw, sh) = self.geom.pane_slot_px(*rect);
        float_border_edge(x, y, sx, sy, sw, sh, FLOAT_RESIZE_BAND)
    }

    /// The edge being dragged, when the armed gesture is a resize.
    pub(crate) fn float_drag_edge(&self) -> Option<FloatEdge> {
        match self.float_drag?.gesture {
            FloatGesture::Resize(edge) => Some(edge),
            FloatGesture::Move => None,
        }
    }

    /// Arm a move or a resize when the press is on the overlay. A press in
    /// the border band resizes; a press in the body moves. Focus follows.
    /// A press on the tile underneath returns `false`.
    pub(crate) fn begin_float_drag(&mut self, x: usize, y: usize) -> bool {
        let Some(placement) = self.floated else {
            return false;
        };
        if self.floated_here() != Some(placement.pane) {
            return false;
        }
        let gesture = if let Some(edge) = self.float_edge_at(x, y) {
            FloatGesture::Resize(edge)
        } else if self.pane_at_px(x, y) == Some(placement.pane) {
            FloatGesture::Move
        } else {
            return false;
        };
        self.float_drag = Some(FloatDrag {
            gesture,
            origin: placement.rect,
            start_x: x,
            start_y: y,
            last_pty: Instant::now()
                .checked_sub(FLOAT_PTY_THROTTLE)
                .unwrap_or_else(Instant::now),
            pty_pending: false,
        });
        self.focus(placement.pane);
        true
    }

    /// Move or resize the overlay by the whole cells since the press.
    /// A resize shows the new rectangle immediately and resizes the PTY at
    /// most every [`FLOAT_PTY_THROTTLE`]. `Ok(false)` when no drag is armed.
    pub(crate) fn update_float_drag(&mut self, x: usize, y: usize) -> Result<bool> {
        self.update_float_drag_at(x, y, Instant::now())
    }

    fn update_float_drag_at(&mut self, x: usize, y: usize, now: Instant) -> Result<bool> {
        let Some(drag) = self.float_drag else {
            return Ok(false);
        };
        let cell_w = self.geom.cell_w.max(1);
        let cell_h = self.geom.cell_h.max(1);
        let dcol = (x as isize).saturating_sub(drag.start_x as isize) / cell_w as isize;
        let drow = (y as isize).saturating_sub(drag.start_y as isize) / cell_h as isize;
        let gesture = drag.gesture;
        let origin = drag.origin;
        let due = now.saturating_duration_since(drag.last_pty) >= FLOAT_PTY_THROTTLE;
        match gesture {
            FloatGesture::Move => {
                let col = (origin.col as isize).saturating_add(dcol).max(0) as usize;
                let row = (origin.row as isize).saturating_add(drow).max(0) as usize;
                self.move_float(col, row)?;
            }
            FloatGesture::Resize(edge) => {
                let bounds = CellRect {
                    col: 0,
                    row: 0,
                    cols: self.cols,
                    rows: self.rows,
                };
                let next = anchored_float_rect(
                    origin,
                    bounds,
                    self.geom.min_cols(),
                    self.geom.min_rows(),
                    edge,
                    dcol,
                    drow,
                );
                self.preview_float_rect(next)?;
                let visible = self.floated.map(|placement| placement.rect).unwrap_or(next);
                let pane = self.floated.map(|placement| placement.pane);
                let size_changed = pane.is_some_and(|pane| {
                    self.panes.get(&pane).is_some_and(|runtime| {
                        let (cols, rows) = self.geom.content_cells(visible);
                        runtime.cols != cols || runtime.rows != rows
                    })
                });
                if let Some(drag) = self.float_drag.as_mut() {
                    drag.pty_pending = size_changed;
                }
                if size_changed && due {
                    self.commit_float_pty_at(now)?;
                }
            }
        }
        Ok(true)
    }

    /// Show `rect` without changing the child. The stored placement is the
    /// rectangle after clamping it into the window.
    fn preview_float_rect(&mut self, rect: CellRect) -> Result<()> {
        let Some(prior) = self.floated else {
            return Ok(());
        };
        let drag = self.float_drag;
        self.floated = Some(FloatPlacement {
            pane: prior.pane,
            rect,
        });
        let rects = match self.window_rects(self.active_window()) {
            Ok(rects) => rects,
            Err(error) => {
                self.floated = Some(prior);
                return Err(error);
            }
        };
        self.rects = rects;
        self.float_drag = drag;
        if let Some(visible) = self
            .rects
            .iter()
            .rev()
            .find_map(|(pane, rect)| (*pane == prior.pane).then_some(*rect))
        {
            self.floated = Some(FloatPlacement {
                pane: prior.pane,
                rect: visible,
            });
        }
        Ok(())
    }

    /// Resize the floating pane's PTY to the rectangle already on screen.
    fn commit_float_pty_at(&mut self, now: Instant) -> Result<()> {
        let Some(placement) = self.floated else {
            return Ok(());
        };
        let drag = self.float_drag;
        let rects = self.window_rects(self.active_window())?;
        self.float_drag = drag;
        self.apply_rects(rects, self.geom)?;
        self.float_drag = drag;
        if let Some(visible) = self
            .rects
            .iter()
            .rev()
            .find_map(|(pane, rect)| (*pane == placement.pane).then_some(*rect))
        {
            self.floated = Some(FloatPlacement {
                pane: placement.pane,
                rect: visible,
            });
        }
        if let Some(drag) = self.float_drag.as_mut() {
            drag.pty_pending = false;
            drag.last_pty = now;
        }
        Ok(())
    }

    /// Grow or shrink the focused floating pane by whole cells from its right
    /// and bottom edges. `Ok(false)` when nothing is floating, another pane
    /// has focus, or the rectangle cannot change.
    pub(crate) fn nudge_float(&mut self, dcols: isize, drows: isize) -> Result<bool> {
        let Some(placement) = self.floated else {
            return Ok(false);
        };
        if self.floated_here() != Some(placement.pane) || self.focused_id() != placement.pane {
            return Ok(false);
        }
        if dcols == 0 && drows == 0 {
            return Ok(false);
        }
        let edge = match (dcols != 0, drows != 0) {
            (true, false) => FloatEdge::Right,
            (false, true) => FloatEdge::Bottom,
            _ => FloatEdge::BottomRight,
        };
        let bounds = CellRect {
            col: 0,
            row: 0,
            cols: self.cols,
            rows: self.rows,
        };
        let next = anchored_float_rect(
            placement.rect,
            bounds,
            self.geom.min_cols(),
            self.geom.min_rows(),
            edge,
            dcols,
            drows,
        );
        if next == placement.rect {
            return Ok(false);
        }
        self.floated = Some(FloatPlacement {
            pane: placement.pane,
            rect: next,
        });
        let rects = match self.window_rects(self.active_window()) {
            Ok(rects) => rects,
            Err(error) => {
                self.floated = Some(placement);
                return Err(error);
            }
        };
        if let Err(error) = self.apply_rects(rects, self.geom) {
            self.floated = Some(placement);
            return Err(error);
        }
        if let Some(visible) = self
            .rects
            .iter()
            .rev()
            .find_map(|(pane, rect)| (*pane == placement.pane).then_some(*rect))
        {
            self.floated = Some(FloatPlacement {
                pane: placement.pane,
                rect: visible,
            });
        }
        Ok(true)
    }

    /// Drop the armed overlay drag. A resize that has not yet reached the
    /// child is applied now. `true` when a drag was armed.
    pub(crate) fn end_float_drag(&mut self) -> bool {
        let Some(drag) = self.float_drag.take() else {
            return false;
        };
        if drag.pty_pending {
            let _ = self.commit_float_pty_at(Instant::now());
        }
        true
    }

    /// True while an overlay drag is armed.
    pub(crate) fn float_drag_active(&self) -> bool {
        self.float_drag.is_some()
    }

    /// Put the floated pane back in the tile. `Ok(false)` when nothing is floating.
    pub(crate) fn dock_float(&mut self) -> Result<bool> {
        let Some(prior) = self.floated.take() else {
            self.float_drag = None;
            return Ok(false);
        };
        let prior_drag = self.float_drag.take();
        let applied = self
            .window_rects(self.active_window())
            .and_then(|rects| self.apply_rects(rects, self.geom));
        if let Err(error) = applied {
            self.floated = Some(prior);
            self.float_drag = prior_drag;
            return Err(error);
        }
        Ok(true)
    }

    /// Window slot of the overlay, before a later edit moves or closes that tab.
    /// The overlay's tab does not have to be the selected one.
    pub(crate) fn floated_window_slot(&self) -> Option<u32> {
        let placement = self.floated?;
        let window = self.domain.pane_owner(placement.pane)?;
        let slot = self.window_ids().iter().position(|id| *id == window)?;
        u32::try_from(slot).ok()
    }

    /// True while an overlay placement exists, including on a tab that is not selected.
    pub(crate) fn overlay_placed(&self) -> bool {
        self.floated.is_some()
    }

    /// The active overlay as a record keyed by session and place.
    pub(crate) fn float_record(&self, space: &str) -> Option<SavedFloat> {
        let placement = self.floated?;
        let session = self.pane_session_name(placement.pane)?;
        let window = self.domain.pane_owner(placement.pane)?;
        let window_slot = self.window_ids().iter().position(|id| *id == window)?;
        let pane_slot = self
            .domain
            .window(window)?
            .layout
            .panes()
            .iter()
            .position(|id| *id == placement.pane)?;
        Some(SavedFloat {
            space: space.to_string(),
            session,
            window_slot: u32::try_from(window_slot).ok()?,
            pane_slot: u32::try_from(pane_slot).ok()?,
            col: u32::try_from(placement.rect.col).ok()?,
            row: u32::try_from(placement.rect.row).ok()?,
            cols: u32::try_from(placement.rect.cols).ok()?,
            rows: u32::try_from(placement.rect.rows).ok()?,
        })
    }

    /// Replace this window's saved overlay with the live one, or drop it
    /// when the window is tiled.
    pub(crate) fn sync_saved_float(&self, space: &str, records: &mut SavedFloats) {
        self.sync_saved_float_window(space, records, None);
    }

    /// Like `sync_saved_float`, but `prior_window` is the overlay's tab
    /// before an edit that moves or closes that tab. The selected tab
    /// afterwards can be a different window, and clearing only that index
    /// leaves the old record to float another pane.
    pub(crate) fn sync_saved_float_window(
        &self,
        space: &str,
        records: &mut SavedFloats,
        prior_window: Option<u32>,
    ) {
        let Some(session) = self
            .floated
            .and_then(|placement| self.pane_session_name(placement.pane))
            .or_else(|| self.pane_session_name(self.focused_id()))
        else {
            return;
        };
        let Ok(window_slot) = prior_window
            .map(Ok)
            .unwrap_or_else(|| u32::try_from(self.selected_tab_index()))
        else {
            return;
        };
        records.floats.retain(|saved| {
            !(saved.space == space && saved.session == session && saved.window_slot == window_slot)
        });
        if let Some(record) = self.float_record(space) {
            records.upsert(record);
        }
    }

    /// Drop or rekey the saved overlay after a tab edit.
    ///
    /// `prior_slot` is the overlay's window index before the edit. Closing
    /// an earlier tab leaves the overlay up and moves it to a lower index,
    /// and the record has to follow. An overlay that is gone is dropped.
    /// An overlay that still occupies `prior_slot` is left alone.
    pub(crate) fn sync_float_after_tab_edit(
        &self,
        space: &str,
        records: &mut SavedFloats,
        prior_slot: u32,
    ) -> bool {
        if self.overlay_placed() {
            match self.floated_window_slot() {
                // Same index: the record already names this tab.
                Some(slot) if slot == prior_slot => return false,
                // The pane is placed, but its tab index is not visible.
                // Dropping the record here would lose a live overlay.
                None => return false,
                Some(_) => {}
            }
        }
        let before = records.floats.clone();
        self.sync_saved_float_window(space, records, Some(prior_slot));
        records.floats != before
    }

    /// Float the pane named by this space's record for the active window.
    /// `Ok(false)` when that place was not saved or is not in the window.
    pub(crate) fn restore_space_float(
        &mut self,
        space: &str,
        records: &SavedFloats,
    ) -> Result<bool> {
        if self.floated.is_some() && self.floated_here().is_none() {
            self.floated = None;
            self.float_drag = None;
        }
        let Some(session) = self.pane_session_name(self.focused_id()) else {
            return Ok(false);
        };
        let Ok(window_slot) = u32::try_from(self.selected_tab_index()) else {
            return Ok(false);
        };
        let Some(saved) = records.floats.iter().find(|saved| {
            saved.space == space && saved.session == session && saved.window_slot == window_slot
        }) else {
            return Ok(false);
        };
        self.restore_float(saved)
    }

    /// Apply `records` for `space` the first time that space's layout is shown.
    /// A later refresh of the same space leaves a moved overlay where it is.
    /// A record that cannot be applied yet stays pending for the next refresh.
    pub(crate) fn apply_open_space_float(
        &mut self,
        space: &str,
        records: &SavedFloats,
    ) -> Result<bool> {
        if self.float_restored_space.as_deref() == Some(space) {
            return Ok(false);
        }
        let applied = self.restore_space_float(space, records)?;
        let pending = records.floats.iter().any(|saved| saved.space == space) && !applied;
        if !pending {
            self.float_restored_space = Some(space.to_string());
        }
        Ok(applied)
    }

    /// Float the pane named by `saved` when it is on the active session and tab.
    pub(crate) fn restore_float(&mut self, saved: &SavedFloat) -> Result<bool> {
        let session = self
            .domain
            .session(self.session_id())
            .map(|session| session.name.clone());
        if session.as_deref() != Some(saved.session.as_str()) {
            return Ok(false);
        }
        let Some(&window) = self.window_ids().get(saved.window_slot as usize) else {
            return Ok(false);
        };
        if window != self.active_window() {
            return Ok(false);
        }
        let Some(pane) = self
            .domain
            .window(window)
            .and_then(|window| window.layout.panes().get(saved.pane_slot as usize).copied())
        else {
            return Ok(false);
        };
        self.float_pane(
            pane,
            CellRect {
                col: saved.col as usize,
                row: saved.row as usize,
                cols: saved.cols as usize,
                rows: saved.rows as usize,
            },
        )
    }

    /// Leave zoom before a topology edit (split, retile, move); tmux does
    /// the same so the new pane is visible. Also docks a float. Clears zoom
    /// even when it lives on an inactive tab.
    pub(crate) fn unzoom(&mut self) -> Result<()> {
        if self.floated.is_some() {
            self.dock_float()?;
        }
        if self.zoomed.is_some() {
            self.set_zoom(None)?;
        }
        Ok(())
    }

    fn floated_rect(&self) -> Option<(PaneId, CellRect)> {
        self.floated
            .map(|placement| (placement.pane, placement.rect))
    }

    /// The floated pane when it lives in the active tab.
    fn floated_here(&self) -> Option<PaneId> {
        self.floated.and_then(|placement| {
            self.domain
                .window(self.active_window())
                .is_some_and(|window| window.layout.contains_pane(placement.pane))
                .then_some(placement.pane)
        })
    }

    pub(crate) fn window_rects(&self, window: WindowId) -> Result<Vec<(PaneId, CellRect)>> {
        rects_for(
            &self.domain,
            window,
            self.cols,
            self.rows,
            self.geom,
            self.zoomed,
            self.floated_rect(),
        )
    }

    #[cfg(test)]
    pub(crate) fn resize(&mut self, cols: usize, rows: usize) -> Result<()> {
        self.resize_with_geom(cols, rows, self.geom)
    }

    pub(crate) fn resize_with_geom(
        &mut self,
        cols: usize,
        rows: usize,
        geom: HostGeom,
    ) -> Result<()> {
        let rects = rects_for(
            &self.domain,
            self.active_window(),
            cols,
            rows,
            geom,
            self.zoomed,
            self.floated_rect(),
        )?;
        self.apply_rects(rects, geom)?;
        self.cols = cols;
        self.rows = rows;
        self.geom = geom;
        Ok(())
    }

    fn apply_rects(&mut self, rects: Vec<(PaneId, CellRect)>, geom: HostGeom) -> Result<()> {
        let mut resized = Vec::with_capacity(rects.len());
        for (pane, rect) in &rects {
            let Some(runtime) = self.panes.get_mut(pane) else {
                self.restore_dimensions(&resized);
                anyhow::bail!("missing runtime for pane {pane}");
            };
            let prior = (runtime.cols, runtime.rows);
            let (cols, rows) = geom.content_cells(*rect);
            if let Err(error) = runtime.resize_cells(cols, rows, geom.cell_w, geom.cell_h) {
                self.restore_dimensions(&resized);
                return Err(error).with_context(|| format!("resize pane {pane}"));
            }
            resized.push((*pane, prior.0, prior.1));
        }
        self.rects = rects;
        Ok(())
    }

    fn restore_dimensions(&mut self, dimensions: &[(PaneId, usize, usize)]) {
        for (pane, cols, rows) in dimensions.iter().rev() {
            if let Some(runtime) = self.panes.get_mut(pane) {
                let cell_w = runtime.cell_w;
                let cell_h = runtime.cell_h;
                let _ = runtime.resize_cells(*cols, *rows, cell_w, cell_h);
            }
        }
    }

    fn close_pane(&mut self, pane: PaneId) -> Result<()> {
        let window = self
            .domain
            .pane_owner(pane)
            .with_context(|| format!("pane {pane} has no owning window"))?;
        let prior_domain = self.domain.clone();
        let prior_view = self.view.clone();
        let prior_rects = self.rects.clone();
        let prior_zoom = self.zoomed;
        let prior_float = self.floated;
        let prior_drag = self.float_drag;
        if prior_zoom == Some(pane) {
            self.zoomed = None;
        }
        if prior_float.is_some_and(|placement| placement.pane == pane) {
            self.floated = None;
            self.float_drag = None;
        }
        let prior_focus = self.view.focused_pane(window).unwrap_or(pane);
        let next_focus = self
            .domain
            .close_pane(window, pane, prior_focus)
            .with_context(|| format!("close pane {pane}"))?;
        self.view.set_focused_pane(window, next_focus);
        // Inactive tabs keep their layout in the domain; rects/PTYs stay
        // those of the visible window (no focus steal, no stale visible rects).
        if window == self.active_window() {
            let rects = match self.window_rects(window) {
                Ok(rects) => rects,
                Err(error) => {
                    self.domain = prior_domain;
                    self.view = prior_view;
                    self.zoomed = prior_zoom;
                    self.floated = prior_float;
                    self.float_drag = prior_drag;
                    return Err(error);
                }
            };
            if let Err(error) = self.apply_rects(rects, self.geom) {
                self.domain = prior_domain;
                self.view = prior_view;
                self.rects = prior_rects;
                self.zoomed = prior_zoom;
                self.floated = prior_float;
                self.float_drag = prior_drag;
                return Err(error);
            }
            if let Some(runtime) = self.panes.get_mut(&next_focus) {
                runtime.unseen_output = false;
                runtime.attention = None;
            }
        }
        self.panes.remove(&pane);
        Ok(())
    }

    pub(crate) fn focus(&mut self, pane: PaneId) -> bool {
        if self.panes.contains_key(&pane)
            && self
                .domain
                .window(self.active_window())
                .is_some_and(|window| window.layout.contains_pane(pane))
        {
            // Focusing a hidden sibling leaves zoom (tmux `select-pane`).
            if self.zoomed_here().is_some_and(|zoomed| zoomed != pane)
                && self.set_zoom(None).is_err()
            {
                return false;
            }
            let prior = self.focused_id();
            if prior != pane {
                if let Some(old) = self.panes.get_mut(&prior) {
                    if old.is_active() {
                        old.finish_watch = true;
                    }
                }
                self.last_pane.insert(self.active_window(), prior);
            }
            self.view.set_focused_pane(self.active_window(), pane);
            let focused = self.panes.get_mut(&pane).expect("checked");
            focused.unseen_output = false;
            focused.attention = None;
            focused.finish_watch = false;
            true
        } else {
            false
        }
    }

    /// Sidebar session row (issue #175): select `tab`, then focus the pane
    /// at `pane_index` in that tab's layout order. A pane hidden by zoom
    /// comes back into view. The layout ratios are left alone, and nothing
    /// is written to the pane. An unknown tab or pane does nothing.
    pub(crate) fn focus_session_row(&mut self, tab: usize, pane_index: usize) -> bool {
        let ids = self.window_ids();
        let Some(&window) = ids.get(tab) else {
            return false;
        };
        if self.view.window != Some(window) && self.select_tab(tab).ok() != Some(true) {
            return false;
        }
        let panes = self
            .domain
            .window(window)
            .map(|win| win.layout.panes())
            .unwrap_or_default();
        let Some(&pane) = panes.get(pane_index) else {
            return false;
        };
        self.focus(pane)
    }

    pub(crate) fn focus_neighbor(&mut self, direction: FocusDirection) -> bool {
        // Neighbors are hidden while zoomed; leave zoom, then navigate.
        if self.zoomed_here().is_some() && self.set_zoom(None).is_err() {
            return false;
        }
        let focused = self.focused_id();
        let Some((_, current)) = self.rects.iter().find(|(pane, _)| *pane == focused) else {
            return false;
        };
        let current_center = (
            current.col.saturating_mul(2).saturating_add(current.cols),
            current.row.saturating_mul(2).saturating_add(current.rows),
        );
        let mut candidates = self
            .rects
            .iter()
            .filter(|(pane, _)| *pane != focused)
            .filter_map(|(pane, rect)| {
                let center = (
                    rect.col.saturating_mul(2).saturating_add(rect.cols),
                    rect.row.saturating_mul(2).saturating_add(rect.rows),
                );
                let in_direction = match direction {
                    FocusDirection::Left => center.0 < current_center.0,
                    FocusDirection::Right => center.0 > current_center.0,
                    FocusDirection::Up => center.1 < current_center.1,
                    FocusDirection::Down => center.1 > current_center.1,
                };
                if !in_direction {
                    return None;
                }
                let horizontal = matches!(direction, FocusDirection::Left | FocusDirection::Right);
                let (primary, orthogonal, overlaps) = if horizontal {
                    (
                        center.0.abs_diff(current_center.0),
                        center.1.abs_diff(current_center.1),
                        ranges_overlap(
                            current.row,
                            current.row.saturating_add(current.rows),
                            rect.row,
                            rect.row.saturating_add(rect.rows),
                        ),
                    )
                } else {
                    (
                        center.1.abs_diff(current_center.1),
                        center.0.abs_diff(current_center.0),
                        ranges_overlap(
                            current.col,
                            current.col.saturating_add(current.cols),
                            rect.col,
                            rect.col.saturating_add(rect.cols),
                        ),
                    )
                };
                Some((!overlaps, primary, orthogonal, pane.get(), *pane))
            })
            .collect::<Vec<_>>();
        candidates
            .sort_unstable_by_key(|candidate| (candidate.0, candidate.1, candidate.2, candidate.3));
        candidates
            .first()
            .is_some_and(|(_, _, _, _, pane)| self.focus(*pane))
    }

    pub(crate) fn close_focused(&mut self) -> Result<bool> {
        let pane = self.focused_id();
        let active_panes = self
            .domain
            .window(self.active_window())
            .map(|window| window.layout.pane_count())
            .unwrap_or(0);
        if active_panes > 1 {
            self.close_pane(pane)?;
            return Ok(true);
        }
        if self.tab_count() > 1 {
            return self.close_tab();
        }
        if self.is_placeholder(pane) {
            self.panes.remove(&pane);
            return Ok(true);
        }
        Ok(false)
    }

    pub(crate) fn focused_id(&self) -> PaneId {
        self.view
            .focused_pane(self.active_window())
            .or_else(|| {
                self.domain
                    .window(self.active_window())
                    .and_then(|window| window.layout.panes().first().copied())
            })
            .expect("live mux window always has one pane")
    }

    pub(crate) fn focused(&self) -> &PaneRuntime {
        self.panes
            .get(&self.focused_id())
            .expect("focused pane always has a runtime")
    }

    pub(crate) fn focused_mut(&mut self) -> &mut PaneRuntime {
        let pane = self.focused_id();
        self.panes
            .get_mut(&pane)
            .expect("focused pane always has a runtime")
    }

    pub(crate) fn pane(&self, id: PaneId) -> Option<&PaneRuntime> {
        self.panes.get(&id)
    }

    pub(crate) fn pane_mut(&mut self, id: PaneId) -> Option<&mut PaneRuntime> {
        self.panes.get_mut(&id)
    }

    /// Any live pane (any tab) by its stable numeric id.
    pub(crate) fn pane_id_by_raw(&self, raw: u64) -> Option<PaneId> {
        self.panes.keys().copied().find(|id| id.get() == raw)
    }

    pub(crate) fn panes_and_rects(&self) -> impl Iterator<Item = (PaneId, &PaneRuntime, CellRect)> {
        self.rects
            .iter()
            .filter_map(|(pane, rect)| self.panes.get(pane).map(|runtime| (*pane, runtime, *rect)))
    }

    /// Take per-pane emulator damage for the next frame.
    pub(crate) fn take_pane_damage(&mut self) -> HashMap<PaneId, prismattyc_core::GridDamage> {
        self.panes
            .iter_mut()
            .map(|(id, pane)| {
                let damage = pane.emulator.take_damage();
                #[cfg(native_transport)]
                {
                    let current = pane.native_scene().map(|scene| scene.frame().context);
                    let changed = current != pane.last_native_damage;
                    pane.last_native_damage = current;
                    if changed {
                        let content = pane.content();
                        return (
                            *id,
                            prismattyc_core::GridDamage::full(content.rows(), content.columns()),
                        );
                    }
                    if let Some(current) = current {
                        return (
                            *id,
                            prismattyc_core::GridDamage::empty(
                                current.rows as usize,
                                current.columns as usize,
                            ),
                        );
                    }
                }
                (*id, damage)
            })
            .collect()
    }

    pub(crate) fn rects(&self) -> impl DoubleEndedIterator<Item = (PaneId, CellRect)> + '_ {
        self.rects.iter().copied()
    }

    #[cfg(test)]
    pub(crate) fn pane_at_cell(&self, col: usize, row: usize) -> Option<(PaneId, usize, usize)> {
        self.rects_back_to_front()
            .into_iter()
            .rev()
            .find_map(|(pane, rect)| {
                let inside = col >= rect.col
                    && row >= rect.row
                    && col < rect.col.saturating_add(rect.cols)
                    && row < rect.row.saturating_add(rect.rows);
                inside.then(|| (pane, row - rect.row, col - rect.col))
            })
    }

    pub(crate) const fn cols(&self) -> usize {
        self.cols
    }

    pub(crate) const fn rows(&self) -> usize {
        self.rows
    }

    pub(crate) fn pane_count(&self) -> usize {
        self.rects.len()
    }

    /// Authoritative leaf count for the active window's domain layout.
    /// Use this for `host_geom` (pane_gap on/off). `pane_count()` is the
    /// cached visible rects and can lag a tab switch by one command.
    pub(crate) fn active_pane_count(&self) -> usize {
        self.domain
            .window(self.active_window())
            .map(|win| win.layout.panes().len())
            .unwrap_or(0)
    }

    /// Panes holding an agent attention request (Graphite status counts).
    pub(crate) fn attention_count(&self) -> usize {
        self.panes
            .values()
            .filter(|pane| pane.attention.is_some())
            .count()
    }

    /// Graphite pane title row text: the session or pane name, then muted
    /// detail (the OSC title under a session name, else the git label).
    /// Names come from the same fields as the classic handle titles.
    pub(crate) fn pane_header_text(&self, pane: PaneId) -> (String, Option<String>) {
        let runtime = self.panes.get(&pane);
        let index = self
            .domain
            .window(self.active_window())
            .map(|win| win.layout.panes())
            .and_then(|panes| panes.iter().position(|id| *id == pane))
            .unwrap_or(0);
        let named =
            runtime.and_then(|r| r.attach_name.clone().or_else(|| r.attach_session.clone()));
        let title = runtime
            .and_then(|r| r.title.clone())
            .filter(|t| !t.is_empty());
        match named {
            Some(name) => {
                let detail = title.filter(|t| *t != name);
                (
                    name,
                    detail.or_else(|| self.git_info.label(pane).map(str::to_string)),
                )
            }
            None => (
                title.unwrap_or_else(|| format!("pane {}", index + 1)),
                self.git_info.label(pane).map(str::to_string),
            ),
        }
    }

    pub(crate) fn unseen_count(&self) -> usize {
        self.panes
            .values()
            .filter(|pane| pane.unseen_output)
            .count()
    }

    /// Sum of MailAttention depths. Title chrome only; the glyph is binary.
    pub(crate) fn mail_depth_total(&self) -> u32 {
        self.panes.values().map(|pane| pane.mail_depth).sum()
    }

    /// Panes whose mail depth rose since `last`. Updates `last`.
    ///
    /// The first observation of a pane is a baseline, not a rise. Dead pane
    /// keys are dropped so the map does not grow without bound.
    pub(crate) fn take_mail_rises(
        &self,
        last: &mut std::collections::BTreeMap<u64, u32>,
    ) -> Vec<(String, u32)> {
        let mut rises = Vec::new();
        let mut live = std::collections::BTreeSet::new();
        for (id, pane) in &self.panes {
            let key = id.get();
            live.insert(key);
            match last.get(&key).copied() {
                None => {
                    last.insert(key, pane.mail_depth);
                }
                Some(prev) => {
                    last.insert(key, pane.mail_depth);
                    if pane.mail_depth > prev {
                        let agent = self
                            .pane_session_name(*id)
                            .unwrap_or_else(|| "agent".into());
                        rises.push((agent, pane.mail_depth));
                    }
                }
            }
        }
        last.retain(|key, _| live.contains(key));
        rises
    }

    /// Mail depth per tab, same order as [`Self::tab_infos`].
    pub(crate) fn tab_mail_depths(&self) -> Vec<u32> {
        self.window_ids()
            .into_iter()
            .map(|window| {
                self.domain
                    .window(window)
                    .map(|win| {
                        win.layout
                            .panes()
                            .iter()
                            .map(|pane| {
                                self.panes
                                    .get(pane)
                                    .map(|runtime| runtime.mail_depth)
                                    .unwrap_or(0)
                            })
                            .sum()
                    })
                    .unwrap_or(0)
            })
            .collect()
    }

    /// Panes that rang BEL since the previous take (visual bell /
    /// OS notification). Independent of the unseen-output badge.
    pub(crate) fn take_pending_bells(&mut self) -> Vec<PaneId> {
        std::mem::take(&mut self.pending_bells)
    }

    /// Attention messages emitted since the previous take.
    pub(crate) fn take_pending_attentions(&mut self) -> Vec<(PaneId, String)> {
        std::mem::take(&mut self.pending_attentions)
    }

    /// Process-unique id of this runtime; pane ids repeat across runtimes.
    pub(crate) fn instance(&self) -> u64 {
        self.instance
    }

    /// The host wake, for workers that report back to this window.
    pub(crate) fn wake(&self) -> Option<Wake> {
        self.wake.clone()
    }

    /// Writer-death toasts since the previous take.
    pub(crate) fn take_pending_toasts(&mut self) -> Vec<(PaneId, String)> {
        std::mem::take(&mut self.pending_toasts)
    }

    /// Title of the tab that owns `pane`, for notification text.
    pub(crate) fn pane_tab_title(&self, pane: PaneId) -> Option<String> {
        let window = self.domain.pane_owner(pane)?;
        self.domain.window(window).map(|win| win.title.clone())
    }

    /// Whether `pane` belongs to the currently selected tab.
    pub(crate) fn pane_tab_selected(&self, pane: PaneId) -> bool {
        self.domain
            .pane_owner(pane)
            .is_some_and(|window| window == self.active_window())
    }

    /// Session name that owns `pane`, for notification text.
    pub(crate) fn pane_session_name(&self, pane: PaneId) -> Option<String> {
        let window = self.domain.pane_owner(pane)?;
        let session = self
            .domain
            .sessions()
            .find(|session| session.windows.contains(&window))?;
        Some(session.name.clone())
    }

    /// Apply `MailAttentionChanged`. Depth 0 clears. Unknown pane is a no-op.
    pub(crate) fn apply_mail_attention(&mut self, pane_raw: u64, depth: u32) -> bool {
        let Some(runtime) = self
            .panes
            .iter_mut()
            .find(|(id, _)| id.get() == pane_raw)
            .map(|(_, runtime)| runtime)
        else {
            return false;
        };
        if runtime.mail_depth == depth {
            return false;
        }
        runtime.mail_depth = depth;
        true
    }

    pub(crate) fn active_count(&self) -> usize {
        let now = Instant::now();
        self.panes
            .values()
            .filter(|pane| pane.is_active_at(now))
            .count()
    }

    #[cfg(test)]
    pub(crate) fn drain_all(&mut self) -> (bool, bool) {
        self.drain_all_with_deadline(None)
    }

    pub(crate) fn drain_all_until(&mut self, deadline: Instant) -> (bool, bool) {
        self.drain_all_with_deadline(Some(deadline))
    }

    pub(crate) fn set_color_query_palette(&mut self, palette: ColorQueryPalette) {
        self.color_query_palette = palette;
    }

    pub(crate) fn native_deadline(&self) -> Option<Instant> {
        #[cfg(native_transport)]
        return self
            .panes
            .values()
            .filter_map(|pane| pane.native.as_ref()?.authority.next_wakeup())
            .min();
        #[cfg(not(native_transport))]
        None
    }

    fn drain_all_with_deadline(&mut self, deadline: Option<Instant>) -> (bool, bool) {
        #[cfg(native_transport)]
        let native_dirty = {
            let mut dirty = false;
            for pane in self.panes.values_mut() {
                let Some(native) = &mut pane.native else {
                    continue;
                };
                let expired = native.authority.take_revocation();
                let unavailable = !native.authority.available();
                if unavailable {
                    pane.native = None;
                }
                if expired || unavailable {
                    pane.selection.clear();
                    pane.keyboard_select_mode = false;
                    pane.view_scroll = 0;
                    dirty = true;
                }
            }
            dirty
        };
        #[cfg(not(native_transport))]
        let native_dirty = false;
        let Some(deadline) = deadline else {
            let (dirty, more) = self.drain_all_pass(None);
            return (dirty || native_dirty, more);
        };

        let mut dirty = native_dirty;
        loop {
            if Instant::now() >= deadline {
                return (dirty, true);
            }
            let (pass_dirty, more) = self.drain_all_pass(Some(deadline));
            dirty |= pass_dirty;
            if !more {
                return (dirty, false);
            }
        }
    }

    fn drain_all_pass(&mut self, deadline: Option<Instant>) -> (bool, bool) {
        let focused = self.focused_id();
        let mut pane_ids: Vec<_> = self.panes.keys().copied().collect();
        pane_ids.sort_by_key(|pane| pane.get());
        let mut visible_ids: Vec<_> = self
            .tab_panes()
            .get(self.selected_tab_index())
            .map(|(_, panes)| panes.clone())
            .unwrap_or_default();
        visible_ids.retain(|pane| self.panes.contains_key(pane));
        if !visible_ids.contains(&focused) && self.panes.contains_key(&focused) {
            visible_ids.insert(0, focused);
        }
        visible_ids.retain(|pane| *pane != focused);
        visible_ids.insert(0, focused);
        let mut hidden_ids: Vec<_> = pane_ids
            .into_iter()
            .filter(|pane| !visible_ids.contains(pane))
            .collect();
        let rotate_after_cursor = |ids: &mut Vec<PaneId>, cursor: Option<u64>| {
            if let Some(cursor) = cursor {
                let start = ids.iter().position(|pane| pane.get() > cursor).unwrap_or(0);
                ids.rotate_left(start);
            }
        };
        if deadline.is_some() {
            rotate_after_cursor(&mut visible_ids, self.drain_cursor);
            // Focus always heads the visible tier, with its remaining panes
            // rotating independently from hidden panes.
            if let Some(index) = visible_ids.iter().position(|pane| *pane == focused) {
                visible_ids.remove(index);
            }
            visible_ids.insert(0, focused);
            rotate_after_cursor(&mut hidden_ids, self.hidden_drain_cursor);
        }
        let visible_set: HashSet<_> = visible_ids.iter().copied().collect();
        let foreground_deadline = deadline.map(|deadline| {
            let now = Instant::now();
            now + deadline.saturating_duration_since(now) / 2
        });
        let now = Instant::now();
        let mut dirty = false;
        let mut more = false;
        let mut bells = Vec::new();
        let mut attentions = Vec::new();
        let mut toasts = Vec::new();
        let mut drain_tier = |pane_ids: Vec<PaneId>, tier_deadline: Option<Instant>| {
            for pane in pane_ids {
                if tier_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                    more = true;
                    break;
                }
                if let Some(runtime) = self.panes.get_mut(&pane) {
                    // Inactive tabs keep draining so unseen badges accumulate.
                    runtime
                        .emulator
                        .set_color_query_palette(self.color_query_palette);
                    let (pane_dirty, content_changed, pane_more) =
                        runtime.drain_until(tier_deadline);
                    if tier_deadline.is_some() {
                        if visible_set.contains(&pane) {
                            self.drain_cursor = Some(pane.get());
                        } else {
                            self.hidden_drain_cursor = Some(pane.get());
                        }
                    }
                    let bell = runtime.emulator.take_pending_bell();
                    if bell {
                        bells.push(pane);
                    }
                    if let Some(message) = runtime.emulator.take_pending_attention() {
                        runtime.attention = Some(message.clone());
                        attentions.push((pane, message));
                        dirty = true;
                    }
                    if let Some(text) = runtime.emulator.take_pending_title() {
                        let title = pane_title_from_osc(&text);
                        if accept_osc_title(runtime.title_pinned, &runtime.title, &title) {
                            runtime.title = title;
                            dirty = true;
                        }
                    }
                    if let Some(label) = runtime.log_write_notice.take() {
                        toasts.push((pane, label));
                    }
                    let prior_unseen = runtime.unseen_output;
                    let host_caused = runtime.output_quiet_until.is_some_and(|until| now < until);
                    apply_unseen_v2(
                        &mut runtime.unseen_output,
                        &mut runtime.last_output_at,
                        &mut runtime.finish_watch,
                        now,
                        pane == focused,
                        content_changed && !host_caused,
                        bell,
                    );
                    dirty |= pane_dirty || runtime.unseen_output != prior_unseen;
                    more |= pane_more;
                }
            }
        };
        drain_tier(visible_ids, foreground_deadline);
        drain_tier(hidden_ids, deadline);
        self.pending_bells.extend(bells);
        self.pending_attentions.extend(attentions);
        self.pending_toasts.extend(toasts);
        let exited: Vec<_> = self
            .panes
            .iter()
            .filter_map(|(pane, runtime)| (!runtime.child_alive).then_some(*pane))
            .collect();
        for pane in exited {
            if !self.panes.contains_key(&pane) {
                continue;
            }
            dirty |= self.close_exited_pane(pane).unwrap_or(false);
        }
        (dirty, more)
    }

    /// Child-exit cascade: close the pane; empty tab closes and
    /// selects the neighbor (same rule as C-S-Q); last pane of the last
    /// tab is left in place so `all_children_exited` can tear down the host.
    fn close_exited_pane(&mut self, pane: PaneId) -> Result<bool> {
        let attached = self.panes.get(&pane).and_then(|runtime| {
            runtime.attach_session.as_ref().map(|session_id| {
                (
                    session_id.clone(),
                    runtime
                        .attach_name
                        .clone()
                        .unwrap_or_else(|| session_id.clone()),
                )
            })
        });
        if let Some((session_id, session)) = attached {
            if !self.attach_exit_succeeded(pane) {
                return self.enter_placeholder(pane);
            }
            let changed = self.close_exited_layout_pane(pane)?;
            self.exited_attach_sessions
                .push((pane, session_id, session));
            return Ok(changed);
        }
        self.close_exited_layout_pane(pane)
    }

    fn attach_exit_succeeded(&mut self, pane: PaneId) -> bool {
        let Some(runtime) = self.panes.get_mut(&pane) else {
            return false;
        };
        if runtime.log_exit_reason.as_deref() == Some("exited 0") {
            return true;
        }
        if runtime.exit_status.is_none() {
            runtime.exit_status = runtime
                .session
                .as_mut()
                .and_then(|session| session.try_wait().ok().flatten());
        }
        runtime
            .exit_status
            .as_ref()
            .is_some_and(|status| status.success())
    }

    fn close_exited_layout_pane(&mut self, pane: PaneId) -> Result<bool> {
        let Some(window) = self.domain.pane_owner(pane) else {
            self.panes.remove(&pane);
            return Ok(true);
        };
        let pane_count = self
            .domain
            .window(window)
            .map(|win| win.layout.pane_count())
            .unwrap_or(0);
        if pane_count > 1 {
            self.close_pane(pane)?;
            return Ok(true);
        }
        if self.tab_count() > 1 {
            let ids = self.window_ids();
            let Some(index) = ids.iter().position(|id| *id == window) else {
                return Ok(false);
            };
            return self.close_tab_at(index);
        }
        Ok(false)
    }

    pub(crate) fn take_exited_attach_sessions(&mut self) -> Vec<(PaneId, String, String)> {
        std::mem::take(&mut self.exited_attach_sessions)
    }

    fn enter_placeholder(&mut self, pane: PaneId) -> Result<bool> {
        self.unzoom()?;
        let Some(runtime) = self.panes.get_mut(&pane) else {
            return Ok(false);
        };
        if runtime.placeholder.is_some() {
            return Ok(false);
        }
        let reason = runtime.log_exit_reason.clone().unwrap_or_else(|| {
            let status = runtime
                .session
                .as_mut()
                .and_then(|session| session.try_wait().ok().flatten());
            format_exit_status(status)
        });
        let name = runtime
            .attach_name
            .clone()
            .unwrap_or_else(|| "session".into());
        runtime.placeholder = Some(Placeholder {
            reason: reason.clone(),
            gone: false,
        });
        runtime.child_alive = false;
        write_placeholder_screen(runtime, &name, &reason, false);
        Ok(true)
    }

    pub(crate) fn mark_attach_session(&mut self, pane: PaneId, id: String, name: String) {
        if let Some(runtime) = self.panes.get_mut(&pane) {
            runtime.attach_session = Some(id);
            runtime.attach_name = Some(name);
            runtime.attach_generation += 1;
        }
    }

    /// Restore a saved seat without starting a command or an attach helper.
    pub(crate) fn saved_session_placeholder(&mut self, pane: PaneId, name: &str) {
        if let Some(runtime) = self.panes.get_mut(&pane) {
            runtime.placeholder = Some(Placeholder {
                reason: "session is stopped".into(),
                gone: false,
            });
            write_placeholder_screen(runtime, name, "session is stopped", false);
        }
    }

    /// Keep a paintable empty slot without a PTY or an input connection.
    pub(crate) fn empty_space_view(&mut self, pane: PaneId) -> Result<()> {
        let old = self
            .panes
            .get(&pane)
            .ok_or_else(|| anyhow::anyhow!("missing pane"))?;
        let (tx, _rx) = mpsc::sync_channel(1);
        let (_grant_tx, grant_rx) = mpsc::channel();
        let mut empty = PaneRuntime::assemble(
            Backing::Empty,
            tx,
            grant_rx,
            old.cols,
            old.outer_rows,
            old.experimental,
            old.alt_screen_scrollback,
            old.cell_w,
            old.cell_h,
        )?;
        empty.child_alive = false;
        empty.placeholder = Some(Placeholder {
            reason: "empty space".into(),
            gone: false,
        });
        empty.emulator.feed(
            b"\x1b[2J\x1b[HEmpty space\r\nMove a session here or create a new space with +.\r\n",
        );
        self.panes.insert(pane, empty);
        Ok(())
    }

    /// Test hook for the async connect path.
    #[cfg(all(test, unix))]
    pub(crate) fn set_async_connect(&mut self, enabled: bool) {
        self.async_connect = enabled;
    }

    /// The pmuxd pane this pane shows: the log replica's, or, while an async
    /// open is still connecting, the pane its argv named.
    pub(crate) fn remote_pane_id(&self, pane: PaneId) -> Option<u64> {
        self.panes.get(&pane)?.remote_id()
    }

    /// The pane in the active window set that shows `remote` of `session`,
    /// including one whose async open is still connecting.
    pub(crate) fn pane_for_remote(&self, session: &str, remote: Option<u64>) -> Option<PaneId> {
        self.tab_panes()
            .into_iter()
            .flat_map(|(_, panes)| panes)
            .find(|pane| {
                self.attach_session_of(*pane) == Some(session)
                    && self.remote_pane_id(*pane) == remote
            })
    }

    /// True when the pane paints from a pane-log subscription.
    pub(crate) fn is_log_backed(&self, pane: PaneId) -> bool {
        self.panes
            .get(&pane)
            .is_some_and(|runtime| runtime.log.is_some())
    }

    /// Replace a nested PTY attach with a log replica of `session_key`.
    ///
    /// Used when a host pane's shell ran `pmux-attach`. Failure
    /// leaves the PTY child in place.
    pub(crate) fn promote_to_log_replica(
        &mut self,
        pane: PaneId,
        session_key: &str,
        session_name: &str,
        socket: &Path,
        attach_pid: Option<u32>,
    ) -> Result<bool> {
        if attach_log::pty_fallback_requested() {
            return Ok(false);
        }
        let Some(runtime) = self.panes.get(&pane) else {
            return Ok(false);
        };
        if runtime.log.is_some() {
            return Ok(true);
        }
        if self.async_connect {
            // The PTY child keeps the pane until the connect lands, so report
            // "not promoted yet"; `finish_promote` swaps the replica in.
            let wake = self.wake.clone();
            if let Some(runtime) = self.panes.get_mut(&pane) {
                if runtime.connect.is_none() {
                    runtime.start_promote(
                        pane,
                        socket.to_path_buf(),
                        session_key.to_owned(),
                        session_name.to_owned(),
                        attach_pid,
                        wake,
                    )?;
                }
            }
            return Ok(false);
        }
        let connection = match attach_log::LogConnection::open_on(socket, session_key) {
            Ok(connection) => connection,
            Err(error) => {
                eprintln!("prismattyc-host: promote session {session_key} failed: {error:#}");
                return Ok(false);
            }
        };
        let cols = runtime.cols;
        let rows = runtime.outer_rows;
        let cell_w = runtime.cell_w;
        let cell_h = runtime.cell_h;
        let experimental = runtime.experimental;
        let alt_screen_scrollback = runtime.alt_screen_scrollback;
        let resolved = connection.session_key().to_string();
        let mut replacement = PaneRuntime::spawn_log_backed(
            pane,
            connection,
            cols,
            rows,
            experimental,
            alt_screen_scrollback,
            self.wake.clone(),
            cell_w,
            cell_h,
        )?;
        replacement.attach_session = Some(resolved);
        replacement.attach_name = Some(session_name.to_string());
        if let Some(old) = self.panes.get_mut(&pane) {
            if let Some(session) = old.session.as_mut() {
                session.kill_and_reap();
            }
        }
        self.panes.insert(pane, replacement);
        Ok(true)
    }

    /// Drop an attach mark: an adopted nested attach exited.
    pub(crate) fn clear_attach_session(&mut self, pane: PaneId) {
        if let Some(runtime) = self.panes.get_mut(&pane) {
            runtime.attach_session = None;
            runtime.attach_name = None;
            runtime.attach_generation += 1;
            // The adoption a pending promote was started for is over.
            if matches!(
                runtime.connect.as_ref().map(|connect| &connect.kind),
                Some(ConnectKind::Promote { .. })
            ) {
                runtime.connect = None;
            }
        }
    }

    pub(crate) fn is_placeholder(&self, pane: PaneId) -> bool {
        self.panes
            .get(&pane)
            .is_some_and(|runtime| runtime.placeholder.is_some())
    }

    pub(crate) fn placeholder_gone(&mut self, pane: PaneId, name: &str) {
        let Some(runtime) = self.panes.get_mut(&pane) else {
            return;
        };
        if let Some(placeholder) = runtime.placeholder.as_mut() {
            placeholder.gone = true;
            let reason = placeholder.reason.clone();
            write_placeholder_screen(runtime, name, &reason, true);
        }
    }

    pub(crate) fn attach_session_of(&self, pane: PaneId) -> Option<&str> {
        self.panes
            .get(&pane)
            .and_then(|runtime| runtime.attach_session.as_deref())
    }

    /// Pane title shown on the strip handle hover.
    pub(crate) fn pane_title(&self, pane: PaneId) -> Option<&str> {
        self.panes
            .get(&pane)
            .and_then(|runtime| runtime.title.as_deref())
    }

    /// Set the pane title locally (the server copy follows through
    /// `pmux rename-pane`; the attach re-emits it as OSC 2). A name pins
    /// the title against the child's OSC updates; an empty name unpins it.
    pub(crate) fn set_pane_title(&mut self, pane: PaneId, title: Option<String>) {
        if let Some(runtime) = self.panes.get_mut(&pane) {
            runtime.title = title.filter(|title| !title.trim().is_empty());
            runtime.title_pinned = runtime.title.is_some();
        }
    }

    /// Adopt the server pane title and pin from a mux snapshot.
    pub(crate) fn apply_server_pane_title(&mut self, pane: PaneId, title: &str, pinned: bool) {
        if let Some(runtime) = self.panes.get_mut(&pane) {
            runtime.apply_server_title(title, pinned);
        }
    }

    pub(crate) fn attach_name_of(&self, pane: PaneId) -> Option<&str> {
        self.panes
            .get(&pane)
            .and_then(|runtime| runtime.attach_name.as_deref())
    }

    /// Replace this pane's process with a new attach command.
    ///
    /// Enter on a placeholder uses this, and so does Space refresh after
    /// pmuxd restarts. The caller decides whether the pane is a dead binding.
    /// The old child may still be subscribed to a pane that no longer exists.
    pub(crate) fn respawn_attach(
        &mut self,
        pane: PaneId,
        program: &str,
        child_args: &[String],
    ) -> Result<bool> {
        let Some(runtime) = self.panes.get(&pane) else {
            return Ok(false);
        };
        let cols = runtime.cols;
        let rows = runtime.outer_rows;
        let cell_w = runtime.cell_w;
        let cell_h = runtime.cell_h;
        let experimental = runtime.experimental;
        let alt_screen_scrollback = runtime.alt_screen_scrollback;
        let attach_session = runtime.attach_session.clone();
        let attach_name = runtime.attach_name.clone();
        let cwd = runtime.cwd_for_split();
        let mut replacement = PaneRuntime::spawn(
            pane,
            program,
            child_args,
            cols,
            rows,
            cwd.as_deref(),
            experimental,
            alt_screen_scrollback,
            self.wake.clone(),
            cell_w,
            cell_h,
            self.space_id.as_deref(),
            self.async_connect,
        )?;
        replacement.attach_session = attach_session;
        replacement.attach_name = attach_name;
        if let Some(old) = self.panes.get_mut(&pane) {
            if let Some(session) = old.session.as_mut() {
                session.kill_and_reap();
            }
        }
        self.panes.insert(pane, replacement);
        Ok(true)
    }

    pub(crate) fn all_children_exited(&self) -> bool {
        self.panes
            .values()
            .all(|pane| !pane.child_alive && pane.placeholder.is_none())
    }

    pub(crate) fn retain_local_terminal(&mut self, pane: PaneId) {
        if let Some(runtime) = self.panes.get_mut(&pane) {
            runtime.keep_local = true;
        }
    }

    pub(crate) fn is_retained_local_terminal(&self, pane: PaneId) -> bool {
        self.panes
            .get(&pane)
            .is_some_and(|runtime| runtime.keep_local)
    }

    pub(crate) fn new_tab(&mut self, program: &str, child_args: &[String]) -> Result<WindowId> {
        self.new_tab_in(program, child_args, None)
    }

    /// Open a tab whose first pane starts in `cwd` (the default directory
    /// when `None`).
    pub(crate) fn new_tab_in(
        &mut self,
        program: &str,
        child_args: &[String],
        cwd: Option<&Path>,
    ) -> Result<WindowId> {
        let (window, pane) = self
            .domain
            .create_window(self.session_id(), "tab")
            .context("create tab")?;
        let rects = match self.window_rects(window) {
            Ok(rects) => rects,
            Err(error) => {
                let _ = self.domain.destroy_window(window);
                return Err(error);
            }
        };
        let root = rects
            .iter()
            .find_map(|(id, rect)| (*id == pane).then_some(*rect))
            .context("new tab pane missing from geometry")?;
        let (pty_cols, pty_rows) = self.geom.content_cells(root);
        let runtime = match PaneRuntime::spawn(
            pane,
            program,
            child_args,
            pty_cols,
            pty_rows,
            cwd,
            self.experimental,
            self.alt_screen_scrollback,
            self.wake.clone(),
            self.geom.cell_w,
            self.geom.cell_h,
            self.space_id.as_deref(),
            self.async_connect,
        ) {
            Ok(runtime) => runtime,
            Err(error) => {
                let _ = self.domain.destroy_window(window);
                return Err(error);
            }
        };
        self.panes.insert(pane, runtime);
        self.last_window = self.view.window;
        self.view.window = Some(window);
        self.view.set_focused_pane(window, pane);
        if let Err(error) = self.apply_rects(rects, self.geom) {
            self.panes.remove(&pane);
            let _ = self.domain.destroy_window(window);
            return Err(error);
        }
        Ok(window)
    }

    pub(crate) fn close_tab(&mut self) -> Result<bool> {
        let ids = self.window_ids();
        let window = self.active_window();
        let index = ids.iter().position(|id| *id == window).unwrap_or(0);
        self.close_tab_at(index)
    }

    /// Leave the current session view without destroying mux-server children.
    ///
    /// Extra tabs close like `C-S-Q`. The last tab tells the host to exit so
    /// attach children drop and the server-owned session stays.
    pub(crate) fn detach_view(&mut self) -> Result<DetachView> {
        if self.tab_count() > 1 {
            self.close_tab()?;
            return Ok(DetachView::ClosedTab);
        }
        Ok(DetachView::ExitHost)
    }

    pub(crate) fn close_tab_at(&mut self, index: usize) -> Result<bool> {
        let ids = self.window_ids();
        if ids.len() <= 1 {
            return Ok(false);
        }
        let Some(&window) = ids.get(index) else {
            return Ok(false);
        };
        let next = if window == self.active_window() {
            if index == 0 {
                ids[1]
            } else {
                ids[index - 1]
            }
        } else {
            self.active_window()
        };
        let next_rects = self.window_rects(next)?;
        self.apply_rects(next_rects, self.geom)?;
        let panes = self
            .domain
            .window(window)
            .map(|win| win.layout.panes())
            .unwrap_or_default();
        self.domain.destroy_window(window).context("destroy tab")?;
        self.fixed_tab_names.remove(&window);
        for pane in panes {
            self.panes.remove(&pane);
        }
        if self
            .zoomed
            .is_some_and(|zoomed| !self.panes.contains_key(&zoomed))
        {
            self.zoomed = None;
        }
        if self
            .floated
            .is_some_and(|placement| !self.panes.contains_key(&placement.pane))
        {
            self.floated = None;
            self.float_drag = None;
        }
        // The closed tab cannot be returned to; the tab we land on is the
        // sensible "last" only if it was already the previous one.
        if self.last_window == Some(window) {
            self.last_window = None;
        }
        self.last_pane.remove(&window);
        self.view.window = Some(next);
        self.view.pane_focus.remove(&window);
        Ok(true)
    }

    pub(crate) fn select_tab(&mut self, index: usize) -> Result<bool> {
        let ids = self.window_ids();
        let Some(&window) = ids.get(index) else {
            return Ok(false);
        };
        if Some(window) == self.view.window {
            return Ok(false);
        }
        let prior = self.focused_id();
        if let Some(old) = self.panes.get_mut(&prior) {
            if old.is_active() {
                old.finish_watch = true;
            }
        }
        let rects = self.window_rects(window)?;
        self.last_window = self.view.window;
        self.view.window = Some(window);
        self.apply_rects(rects, self.geom)?;
        if let Some(focus) = self.view.focused_pane(window) {
            if let Some(runtime) = self.panes.get_mut(&focus) {
                runtime.unseen_output = false;
                runtime.attention = None;
                runtime.finish_watch = false;
            }
        }
        Ok(true)
    }

    pub(crate) fn rename_window(&mut self, window: WindowId, title: &str) -> Result<bool> {
        self.domain.rename_window(window, title)?;
        Ok(true)
    }

    pub(crate) fn fixed_tab_name(&self, window: WindowId) -> Option<&str> {
        self.fixed_tab_names.get(&window).map(String::as_str)
    }

    pub(crate) fn set_fixed_tab_name(
        &mut self,
        window: WindowId,
        name: Option<&str>,
    ) -> Result<bool> {
        anyhow::ensure!(self.domain.window(window).is_some(), "tab no longer exists");
        let name = match name.map(str::trim).filter(|name| !name.is_empty()) {
            Some(name) => {
                anyhow::ensure!(name.len() <= 64, "tab name must be at most 64 bytes");
                anyhow::ensure!(
                    !name.chars().any(char::is_control),
                    "tab name must not contain control characters"
                );
                Some(name.to_string())
            }
            None => None,
        };
        match name {
            Some(name) => {
                if self.fixed_tab_names.get(&window) == Some(&name) {
                    return Ok(false);
                }
                self.fixed_tab_names.insert(window, name);
            }
            None => {
                if self.fixed_tab_names.remove(&window).is_none() {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// Record the Graphite tabs bar just painted; `None` drops it.
    pub(crate) fn set_graphite_bar(&mut self, bar: Option<crate::graphite::BarLayout>) {
        self.graphite_bar = bar;
    }

    pub(crate) fn graphite_bar(&self) -> Option<&crate::graphite::BarLayout> {
        self.graphite_bar.as_ref()
    }

    /// Presentation index for a pixel in the top tab strip, if any.
    /// Slots sit in the window-padded content box so they stay aligned
    /// with `rasterize_tab_strip`. `close` is the right-edge close target.
    #[cfg(test)]
    pub(crate) fn tab_hit_at_px(
        &self,
        px: usize,
        py: usize,
        stride_px: usize,
    ) -> Option<(usize, bool)> {
        match self.tab_strip_hit(px, py, stride_px, false) {
            Some(StripHit::Tab { index, close }) => Some((index, close)),
            Some(StripHit::Pane { tab, .. }) => Some((tab, false)),
            _ => None,
        }
    }

    /// Painted tab rectangles in tab order, for accessibility bounds: the
    /// slots [`Self::tab_strip_hit`] resolves to that tab without a drag
    /// reserve. `None` for a tab the strip does not show.
    pub(crate) fn tab_rects(&self, stride_px: usize) -> Vec<Option<crate::graphite::Rect>> {
        let n = self.tab_count();
        let chrome = self.geom.top_chrome_px;
        if self.geom.chrome.graphite {
            let bar = self.graphite_bar.as_ref().filter(|_| chrome > 0);
            return (0..n)
                .map(|i| bar.and_then(|bar| bar.tabs.get(i)).map(|slot| slot.chip))
                .collect();
        }
        if chrome == 0 || stride_px == 0 {
            return vec![None; n];
        }
        let origin = effective_tab_end_pad(self.geom.window_pad, stride_px);
        let right = stride_px.saturating_sub(origin);
        let y = self.geom.tab_strip_y();
        (0..n)
            .map(|i| {
                let (x0, width) =
                    tab_slot_bounds(i, n, stride_px, self.geom.window_pad, self.geom.rail_gap)?;
                let left = x0.max(origin);
                let end = x0.saturating_add(width).min(right);
                (end > left).then(|| crate::graphite::Rect::new(left, y, end - left, chrome))
            })
            .collect()
    }

    /// Strip hit testing. `reserve_end` leaves a one-cell empty drop
    /// target on the right so a drag can create a tab even when only
    /// one tab is showing.
    pub(crate) fn tab_strip_hit(
        &self,
        px: usize,
        py: usize,
        stride_px: usize,
        reserve_end: bool,
    ) -> Option<StripHit> {
        if self.geom.chrome.graphite {
            if self.geom.top_chrome_px == 0 {
                return None;
            }
            return self
                .graphite_bar
                .as_ref()
                .and_then(|bar| crate::graphite::bar_hit(bar, px, py, reserve_end));
        }
        let n = self.tab_count();
        let chrome = self.geom.top_chrome_px;
        let py = py.checked_sub(self.geom.tab_strip_y())?;
        if n == 0 || chrome == 0 || py >= chrome || stride_px == 0 {
            return None;
        }
        let origin = effective_tab_end_pad(self.geom.window_pad, stride_px);
        let right = stride_px.saturating_sub(origin);
        if px < origin || px >= right {
            return None;
        }
        let end_w = if reserve_end {
            self.geom.cell_w.max(1)
        } else {
            0
        };
        if reserve_end && px >= right.saturating_sub(end_w) {
            return Some(StripHit::EmptyEnd);
        }
        let inner_stride = stride_px.saturating_sub(end_w);
        let index = (0..n).find(|&i| {
            tab_slot_bounds(i, n, inner_stride, self.geom.window_pad, self.geom.rail_gap)
                .is_some_and(|(x0, width)| px >= x0 && px < x0.saturating_add(width))
        })?;
        let (x0, width) = tab_slot_bounds(
            index,
            n,
            inner_stride,
            self.geom.window_pad,
            self.geom.rail_gap,
        )?;
        let title_h = self.geom.cell_h.max(1);
        let handle_row = chrome > title_h;
        let in_handle_row = handle_row && py >= title_h;
        let close = !in_handle_row
            && tab_close_left_with_inset(x0, width, self.geom.cell_w, self.geom.inner_pad)
                .is_some_and(|left| px >= left);
        if !close {
            let panes = self
                .window_at_tab(index)
                .and_then(|window| self.domain.window(window).map(|win| win.layout.panes()))
                .unwrap_or_default();
            if panes.len() > 1 && (!handle_row || in_handle_row) {
                let handle_w = pane_handle_w(self.geom.cell_w);
                let handle_origin = x0.saturating_add(self.geom.inner_pad);
                for (i, pane) in panes.iter().enumerate() {
                    let hx0 = handle_origin.saturating_add(i.saturating_mul(handle_w));
                    if px >= hx0
                        && px < hx0.saturating_add(handle_w)
                        && hx0 + handle_w <= x0 + width
                    {
                        return Some(StripHit::Pane {
                            tab: index,
                            pane: *pane,
                            handle: i,
                        });
                    }
                }
            }
        }
        Some(StripHit::Tab { index, close })
    }

    /// Every split of the active window as a draggable divider, in
    /// depth-first order. Empty when zoomed or single-pane. A floating pane
    /// leaves the tile, so only the splits between the tiled panes that remain
    /// are listed; a click under the floating pane is not theirs (see
    /// [`Self::divider_at`]).
    pub(crate) fn dividers(&self) -> Vec<Divider> {
        if self.zoomed.is_some() {
            return Vec::new();
        }
        let Some(window) = self.domain.window(self.active_window()) else {
            return Vec::new();
        };
        let floated = self.floated_here();
        let rects: HashMap<PaneId, CellRect> = self
            .rects
            .iter()
            .copied()
            .filter(|(pane, _)| Some(*pane) != floated)
            .collect();
        let mut out = Vec::new();
        collect_dividers(&window.layout, &rects, &mut Vec::new(), &mut out);
        out
    }

    /// The divider under a window pixel, if any.
    ///
    /// A floating pane owns every pixel of its slot, so a divider that runs
    /// underneath it is not a hit.
    pub(crate) fn divider_at(&self, px: usize, py: usize, slop: usize) -> Option<Divider> {
        if self.float_owns_px(px, py) {
            return None;
        }
        self.dividers().into_iter().find(|divider| {
            let (x, y, w, h) = self.geom.divider_px(divider, slop);
            px >= x && px < x.saturating_add(w) && py >= y && py < y.saturating_add(h)
        })
    }

    /// Set the ratio of the split at `path` in the active window and
    /// re-fit every pane. `Ok(false)` when the new ratio would violate the
    /// minimum pane size (the layout is left unchanged).
    pub(crate) fn resize_split(&mut self, path: &[bool], ratio: f64) -> Result<bool> {
        let window = self.active_window();
        let Some(current) = self.domain.window(window).map(|win| win.layout.clone()) else {
            return Ok(false);
        };
        let ratio = ratio.clamp(0.02, 0.98);
        let Some(next) = with_ratio(&current, path, ratio) else {
            return Ok(false);
        };
        self.domain
            .set_layout(window, next)
            .context("resize split")?;
        match self.window_rects(window) {
            Ok(rects) => {
                self.apply_rects(rects, self.geom)?;
                Ok(true)
            }
            Err(_) => {
                self.domain
                    .set_layout(window, current)
                    .context("restore split")?;
                Ok(false)
            }
        }
    }

    /// Replace the active window's tree and re-fit every pane; `Ok(false)`
    /// when the layout cannot fit (left unchanged).
    fn replace_layout(&mut self, next: PaneLayout) -> Result<bool> {
        let window = self.active_window();
        let Some(current) = self.domain.window(window).map(|win| win.layout.clone()) else {
            return Ok(false);
        };
        self.domain
            .set_layout(window, next)
            .context("replace layout")?;
        match self.window_rects(window) {
            Ok(rects) => {
                self.apply_rects(rects, self.geom)?;
                Ok(true)
            }
            Err(_) => {
                self.domain
                    .set_layout(window, current)
                    .context("restore layout")?;
                Ok(false)
            }
        }
    }

    /// Exchange the focused pane with its neighbour `delta` slots away in
    /// depth-first order (wrapping); focus follows the pane.
    pub(crate) fn swap_focused(&mut self, delta: i32) -> Result<bool> {
        self.unzoom()?;
        let window = self.active_window();
        let Some(layout) = self.domain.window(window).map(|win| win.layout.clone()) else {
            return Ok(false);
        };
        let order = layout.panes();
        let n = order.len();
        let focused = self.focused_id();
        let Some(index) = order.iter().position(|p| *p == focused) else {
            return Ok(false);
        };
        if n < 2 {
            return Ok(false);
        }
        let other = order[(index as i32 + delta).rem_euclid(n as i32) as usize];
        let Some(next) = layout.swap_leaves(focused, other) else {
            return Ok(false);
        };
        self.replace_layout(next)
    }

    /// Back to front. Tiled panes keep layout order. Floating panes are a
    /// layer above every tile, and the focused floating pane is last so it
    /// paints and hits above the others.
    fn rects_back_to_front(&self) -> Vec<(PaneId, CellRect)> {
        let floated = self.floated_here();
        let focused = self.focused_id();
        let mut tiled = Vec::new();
        let mut floating = Vec::new();
        for (pane, rect) in self.rects() {
            if Some(pane) == floated {
                floating.push((pane, rect));
            } else {
                tiled.push((pane, rect));
            }
        }
        floating.sort_by_key(|(pane, _)| u8::from(*pane == focused));
        tiled.extend(floating);
        tiled
    }

    /// The topmost pane whose full slot, chrome included, contains the
    /// pixel. Floating panes sit above every tiled heading, border, divider
    /// and status mark. Among floating panes the focused one is on top.
    pub(crate) fn pane_at_px(&self, x: usize, y: usize) -> Option<PaneId> {
        self.rects_back_to_front()
            .into_iter()
            .rev()
            .find_map(|(pane, rect)| {
                let (sx, sy, sw, sh) = self.geom.pane_slot_px(rect);
                (x >= sx && x < sx + sw && y >= sy && y < sy + sh).then_some(pane)
            })
    }

    /// True when the topmost slot at this pixel is the floating pane.
    pub(crate) fn float_owns_px(&self, x: usize, y: usize) -> bool {
        self.pane_at_px(x, y)
            .is_some_and(|pane| self.floated_here() == Some(pane))
    }

    /// Exchange two panes of the active window; focus stays where it was.
    /// Used by a same-tab pane drag that ends on another pane's handle.
    pub(crate) fn swap_panes(&mut self, a: PaneId, b: PaneId) -> Result<bool> {
        self.unzoom()?;
        let window = self.active_window();
        let Some(layout) = self.domain.window(window).map(|win| win.layout.clone()) else {
            return Ok(false);
        };
        let Some(next) = layout.swap_leaves(a, b) else {
            return Ok(false);
        };
        self.replace_layout(next)
    }

    /// Rotate every pane of the active window one slot (+1 forward, -1
    /// back); focus stays with the same pane.
    pub(crate) fn rotate_panes(&mut self, delta: i32) -> Result<bool> {
        self.unzoom()?;
        let window = self.active_window();
        let Some(layout) = self.domain.window(window).map(|win| win.layout.clone()) else {
            return Ok(false);
        };
        let Some(next) = layout.rotate_leaves(delta) else {
            return Ok(false);
        };
        self.replace_layout(next)
    }

    pub(crate) fn reorder_tab(&mut self, from: usize, to: usize) -> Result<bool> {
        self.unzoom()?;
        self.domain
            .reorder_window(self.session_id(), from, to)
            .context("reorder tab")
    }

    pub(crate) fn move_pane_to_new_tab(&mut self, pane: PaneId) -> Result<bool> {
        let Some(src) = self.domain.pane_owner(pane) else {
            return Ok(false);
        };
        if self
            .domain
            .window(src)
            .is_some_and(|window| window.layout.pane_count() == 1)
        {
            return Ok(false);
        }
        self.unzoom()?;
        let window = self
            .domain
            .open_window_with_pane(self.session_id(), "tab", pane)
            .context("new tab from pane")?;
        self.last_window = self.view.window;
        self.view.window = Some(window);
        self.view.set_focused_pane(window, pane);
        self.retarget_src_focus_after_move(src, pane);
        let rects = self.window_rects(window)?;
        self.apply_rects(rects, self.geom)?;
        Ok(true)
    }

    #[cfg(test)]
    pub(crate) fn tab_index_at_px(&self, px: usize, py: usize, stride_px: usize) -> Option<usize> {
        self.tab_hit_at_px(px, py, stride_px)
            .map(|(index, _)| index)
    }

    pub(crate) fn window_at_tab(&self, index: usize) -> Option<WindowId> {
        self.window_ids().get(index).copied()
    }

    pub(crate) fn tab_window_by_token(&self, token: u64) -> Option<WindowId> {
        self.window_ids()
            .into_iter()
            .find(|window| window.get() == token)
    }

    pub(crate) fn cycle_tab(&mut self, delta: i32) -> Result<bool> {
        let ids = self.window_ids();
        if ids.len() <= 1 {
            return Ok(false);
        }
        let current = ids
            .iter()
            .position(|id| *id == self.active_window())
            .unwrap_or(0);
        let len = ids.len() as i32;
        let next = (current as i32 + delta).rem_euclid(len) as usize;
        self.select_tab(next)
    }

    /// Jump back to the pane that was focused before the current one in
    /// this tab (tmux `last-pane`). False when there is none or it is gone.
    pub(crate) fn focus_last_pane(&mut self) -> bool {
        let window = self.active_window();
        let Some(pane) = self.last_pane.get(&window).copied() else {
            return false;
        };
        if pane == self.focused_id() {
            return false;
        }
        if !self.panes.contains_key(&pane) {
            self.last_pane.remove(&window);
            return false;
        }
        self.focus(pane)
    }

    /// Select the tab that was active before the current one (tmux
    /// `last-window`). False when there is none or it was closed.
    pub(crate) fn select_last_tab(&mut self) -> Result<bool> {
        let Some(window) = self.last_window else {
            return Ok(false);
        };
        let Some(index) = self.window_ids().iter().position(|id| *id == window) else {
            self.last_window = None;
            return Ok(false);
        };
        self.select_tab(index)
    }

    pub(crate) fn move_focused_to_tab(&mut self, index: usize) -> Result<bool> {
        let ids = self.window_ids();
        let Some(&dest) = ids.get(index) else {
            return Ok(false);
        };
        self.move_pane_to_window(self.focused_id(), dest)
    }

    /// Move `pane` onto `dest`. Identity is preserved (control protocol).
    pub(crate) fn move_pane_to_window(&mut self, pane: PaneId, dest: WindowId) -> Result<bool> {
        let Some(src) = self
            .domain
            .pane_owner(pane)
            .or_else(|| Some(self.active_window()))
        else {
            return Ok(false);
        };
        if dest == src {
            return Ok(false);
        }
        self.unzoom()?;
        let in_dest = |pane: PaneId| {
            self.domain
                .window(dest)
                .is_some_and(|window| window.layout.contains_pane(pane))
        };
        let target = self
            .view
            .focused_pane(dest)
            .filter(|pane| in_dest(*pane))
            .or_else(|| {
                self.domain
                    .window(dest)
                    .and_then(|window| window.layout.panes().first().copied())
            });
        let Some(target) = target else {
            return Ok(false);
        };
        let probe = Some((
            self.cols,
            self.rows,
            self.geom.min_cols(),
            self.geom.min_rows(),
        ));
        let prior_domain = self.domain.clone();
        let prior_view = self.view.clone();
        let prior_rects = self.rects.clone();
        self.domain
            .move_pane(src, dest, pane, target, Axis::Horizontal, 0.5, probe, probe)
            .context("move pane to tab")?;
        if self.view.window != Some(dest) {
            self.last_window = self.view.window;
        }
        // The pane leaves `src`: a stale last-pane entry there must not
        // point at it; in `dest` it displaces the previous focus.
        if self.last_pane.get(&src) == Some(&pane) {
            self.last_pane.remove(&src);
        }
        if let Some(previous) = self.view.focused_pane(dest) {
            if previous != pane {
                self.last_pane.insert(dest, previous);
            }
        }
        self.view.window = Some(dest);
        self.view.set_focused_pane(dest, pane);
        self.retarget_src_focus_after_move(src, pane);
        let fitted = self
            .window_rects(dest)
            .and_then(|rects| self.apply_rects(rects, self.geom));
        if let Err(error) = fitted {
            self.domain = prior_domain;
            self.view = prior_view;
            let _ = self.apply_rects(prior_rects, self.geom);
            return Err(error);
        }
        Ok(true)
    }

    pub(crate) fn move_active_tab(&mut self, delta: i32) -> Result<bool> {
        let ids = self.window_ids();
        if ids.len() <= 1 || delta == 0 {
            return Ok(false);
        }
        let current = ids
            .iter()
            .position(|id| *id == self.active_window())
            .unwrap_or(0);
        let dest = (current as i32 + delta).clamp(0, ids.len() as i32 - 1) as usize;
        if dest == current {
            return Ok(false);
        }
        self.reorder_tab(current, dest)
    }

    pub(crate) fn move_focused_to_relative_tab(&mut self, delta: i32) -> Result<bool> {
        let ids = self.window_ids();
        if ids.len() <= 1 {
            return Ok(false);
        }
        let current = ids
            .iter()
            .position(|id| *id == self.active_window())
            .unwrap_or(0);
        let len = ids.len() as i32;
        let next = (current as i32 + delta).rem_euclid(len) as usize;
        self.move_focused_to_tab(next)
    }

    /// Join the focused pane into the previously active tab, else the next tab.
    pub(crate) fn join_focused_pane(&mut self) -> Result<bool> {
        if let Some(dest) = self.last_window {
            if self.window_ids().contains(&dest) {
                if dest != self.active_window() {
                    return self.move_pane_to_window(self.focused_id(), dest);
                }
            } else {
                self.last_window = None;
            }
        }
        self.move_focused_to_relative_tab(1)
    }

    fn retarget_src_focus_after_move(&mut self, src: WindowId, moved: PaneId) {
        if self.domain.window(src).is_none() {
            self.view.pane_focus.remove(&src);
            return;
        }
        if self.view.focused_pane(src) != Some(moved) {
            return;
        }
        if let Some(remaining) = self
            .domain
            .window(src)
            .and_then(|window| window.layout.panes().into_iter().find(|id| *id != moved))
        {
            self.view.set_focused_pane(src, remaining);
        }
    }

    #[cfg(test)]
    pub(crate) fn pane_unseen(&self, pane: PaneId) -> bool {
        self.panes
            .get(&pane)
            .is_some_and(|runtime| runtime.unseen_output)
    }

    #[cfg(test)]
    pub(crate) fn active_window_id(&self) -> WindowId {
        self.active_window()
    }

    #[cfg(test)]
    pub(crate) fn window_ids_for_test(&self) -> Vec<WindowId> {
        self.window_ids()
    }

    #[cfg(test)]
    pub(crate) fn pane_alive(&self, pane: PaneId) -> bool {
        self.panes
            .get(&pane)
            .is_some_and(|runtime| runtime.child_alive)
    }
}

/// Block until the child is a zombie or gone. Does not reap — `drain`
/// calls `try_wait` so Drop does not signal a recycled PID.
fn wait_for_child_exit(pid: Option<u32>) {
    let Some(pid) = pid else {
        return;
    };
    #[cfg(target_os = "linux")]
    {
        let stat_path = PathBuf::from(format!("/proc/{pid}/stat"));
        loop {
            match std::fs::read_to_string(&stat_path) {
                Err(_) => break,
                Ok(stat) if proc_state_is_zombie(&stat) => break,
                Ok(_) => thread::sleep(Duration::from_millis(20)),
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        while prismattyc_mux::procinfo::pid_alive(pid) {
            thread::sleep(Duration::from_millis(20));
        }
    }
}

#[cfg(target_os = "linux")]
fn proc_state_is_zombie(stat: &str) -> bool {
    stat.rsplit(')')
        .next()
        .and_then(|rest| rest.split_whitespace().next())
        == Some("Z")
}

fn format_exit_status(status: Option<portable_pty::ExitStatus>) -> String {
    match status {
        Some(status) if status.success() => "exited 0".into(),
        Some(status) => {
            let text = status.to_string();
            if text.is_empty() {
                "exited".into()
            } else {
                text
            }
        }
        None => "exited".into(),
    }
}

fn write_placeholder_screen(runtime: &mut PaneRuntime, name: &str, reason: &str, gone: bool) {
    let mut body = format!("\x1b[2J\x1b[H{name}\r\n{reason}\r\n");
    if gone {
        body.push_str(&format!("session {name} is gone\r\n"));
    }
    body.push_str("Enter to reopen\r\n");
    let _ = runtime.emulator.feed(body.as_bytes());
}

fn ranges_overlap(a_start: usize, a_end: usize, b_start: usize, b_end: usize) -> bool {
    a_start < b_end && b_start < a_end
}

/// Which Arrange target a layout's shape matches: one leaf is Single, two
/// side-by-side leaves are Split, two rows of two are Grid. Ratios are
/// ignored so a dragged divider keeps the match; any other shape is `None`.
fn arrange_shape(layout: &PaneLayout) -> Option<ArrangeTarget> {
    let pair = |node: &PaneLayout| {
        matches!(node, PaneLayout::Split(split)
            if split.axis == Axis::Horizontal
                && matches!(*split.first, PaneLayout::Leaf(_))
                && matches!(*split.second, PaneLayout::Leaf(_)))
    };
    match layout {
        PaneLayout::Leaf(_) => Some(ArrangeTarget::Single),
        _ if pair(layout) => Some(ArrangeTarget::Split),
        PaneLayout::Split(split)
            if split.axis == Axis::Vertical && pair(&split.first) && pair(&split.second) =>
        {
            Some(ArrangeTarget::Grid)
        }
        PaneLayout::Split(_) => None,
    }
}

/// Visible rects for `window`. A `zoomed` pane that lives in `window`
/// projects as a single leaf over the whole area; the split tree in the
/// domain is not consulted for its siblings (mux architecture zoom-as-view).
/// Bounding cells of every leaf under `layout`, from the live rects.
fn subtree_bounds(layout: &PaneLayout, rects: &HashMap<PaneId, CellRect>) -> Option<CellRect> {
    let mut acc: Option<(usize, usize, usize, usize)> = None;
    for pane in layout.panes() {
        let Some(rect) = rects.get(&pane) else {
            continue;
        };
        let (x0, y0, x1, y1) = (
            rect.col,
            rect.row,
            rect.col.saturating_add(rect.cols),
            rect.row.saturating_add(rect.rows),
        );
        acc = Some(match acc {
            None => (x0, y0, x1, y1),
            Some((ax0, ay0, ax1, ay1)) => (ax0.min(x0), ay0.min(y0), ax1.max(x1), ay1.max(y1)),
        });
    }
    acc.map(|(x0, y0, x1, y1)| CellRect {
        col: x0,
        row: y0,
        cols: x1.saturating_sub(x0),
        rows: y1.saturating_sub(y0),
    })
}

fn collect_dividers(
    layout: &PaneLayout,
    rects: &HashMap<PaneId, CellRect>,
    path: &mut Vec<bool>,
    out: &mut Vec<Divider>,
) {
    let PaneLayout::Split(split) = layout else {
        return;
    };
    if let (Some(bounds), Some(second)) = (
        subtree_bounds(layout, rects),
        subtree_bounds(&split.second, rects),
    ) {
        out.push(Divider {
            path: path.clone(),
            axis: split.axis,
            bounds,
            boundary: match split.axis {
                Axis::Horizontal => second.col,
                Axis::Vertical => second.row,
            },
        });
    }
    path.push(false);
    collect_dividers(&split.first, rects, path, out);
    path.pop();
    path.push(true);
    collect_dividers(&split.second, rects, path, out);
    path.pop();
}

/// `layout` with the split at `path` given `ratio`; `None` when the path
/// does not end on a split.
fn with_ratio(layout: &PaneLayout, path: &[bool], ratio: f64) -> Option<PaneLayout> {
    match (layout, path.split_first()) {
        (PaneLayout::Split(split), None) => Some(PaneLayout::Split(prismattyc_mux::Split {
            axis: split.axis,
            ratio,
            first: split.first.clone(),
            second: split.second.clone(),
        })),
        (PaneLayout::Split(split), Some((&second, rest))) => {
            let child = if second { &split.second } else { &split.first };
            let replaced = with_ratio(child, rest, ratio)?;
            let (first, second_child) = if second {
                (split.first.clone(), Box::new(replaced))
            } else {
                (Box::new(replaced), split.second.clone())
            };
            Some(PaneLayout::Split(prismattyc_mux::Split {
                axis: split.axis,
                ratio: split.ratio,
                first,
                second: second_child,
            }))
        }
        (PaneLayout::Leaf(_), _) => None,
    }
}

fn rects_for(
    domain: &Domain,
    window: WindowId,
    cols: usize,
    rows: usize,
    geom: HostGeom,
    zoomed: Option<PaneId>,
    floated: Option<(PaneId, CellRect)>,
) -> Result<Vec<(PaneId, CellRect)>> {
    let layout = &domain.window(window).context("mux window missing")?.layout;
    let bounds = CellRect {
        col: 0,
        row: 0,
        cols,
        rows,
    };
    if let Some(pane) = zoomed.filter(|pane| layout.contains_pane(*pane)) {
        return Ok(layout_to_rects(
            &PaneLayout::leaf(pane),
            bounds,
            geom.min_cols(),
            geom.min_rows(),
        )?);
    }
    let floated = floated.filter(|(pane, _)| layout.contains_pane(*pane));
    Ok(rects_with_float(
        layout,
        bounds,
        geom.min_cols(),
        geom.min_rows(),
        floated,
    )?)
}

/// `pixel_*` are the full visible window in pixels (`winsize.ws_xpixel` /
/// `ws_ypixel`), not per-cell. Producers (Claude Code Kitty graphics) divide
/// by `cols`/`rows` to get cell size; 0×0 made them emit a tiny bitmap.
fn pty_size(cols: usize, rows: usize, cell_w: usize, cell_h: usize) -> PtySize {
    prismattyc_emulator::pty_size_with_cell_pixels(cols, rows, cell_w as u32, cell_h as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::process::{Child, Command, Stdio};
    #[cfg(unix)]
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    #[test]
    fn visibility_storm_does_not_redraw_faster_than_500ms() {
        let mut storm = VisibilityStorm::new();
        let start = Instant::now();
        assert!(chunk_needs_redraw(false, true, &mut storm, start));
        assert!(!storm.latched);
        let soon = start + Duration::from_millis(100);
        assert!(
            !chunk_needs_redraw(false, true, &mut storm, soon),
            "a second hide inside 500ms must not redraw"
        );
        assert!(storm.latched);
        assert!(
            chunk_needs_redraw(true, false, &mut storm, soon + Duration::from_millis(10)),
            "a real cell change still redraws inside a storm"
        );
        let settled = soon + Duration::from_millis(VISIBILITY_STORM_MS as u64);
        assert!(
            chunk_needs_redraw(false, true, &mut storm, settled),
            "a single hide after 500ms of stability still redraws"
        );
        assert!(!storm.latched);
        assert!(!chunk_needs_redraw(false, false, &mut storm, settled));
    }

    #[test]
    fn attached_pane_uses_the_daemon_child_cwd_instead_of_spawn_cwd() {
        let live = PathBuf::from("/live/repo");
        let spawn = PathBuf::from("/spawn/repo");
        let osc = PathBuf::from("/osc/repo");
        let mut cache = HashMap::new();
        cache.insert(99, live.clone());
        assert_eq!(
            MuxRuntime::attached_git_cwd(Some(99), Some(&cache), None, Some(spawn.as_path()))
                .as_deref(),
            Some(live.as_path())
        );
        assert_eq!(
            MuxRuntime::attached_git_cwd(
                Some(99),
                Some(&cache),
                Some(osc.as_path()),
                Some(spawn.as_path())
            )
            .as_deref(),
            Some(live.as_path())
        );
        let mut other = HashMap::new();
        other.insert(100, PathBuf::from("/other/repo"));
        assert_eq!(
            MuxRuntime::attached_git_cwd(Some(99), Some(&other), None, Some(spawn.as_path()))
                .as_deref(),
            Some(spawn.as_path())
        );
        let empty = HashMap::new();
        assert_eq!(
            MuxRuntime::attached_git_cwd(Some(99), Some(&empty), None, Some(spawn.as_path()))
                .as_deref(),
            Some(spawn.as_path())
        );
        assert_eq!(
            MuxRuntime::attached_git_cwd(
                Some(99),
                Some(&empty),
                Some(osc.as_path()),
                Some(spawn.as_path())
            )
            .as_deref(),
            Some(osc.as_path())
        );
    }

    #[test]
    fn pty_size_reports_window_pixels_not_per_cell() {
        let size = pty_size(80, 24, 10, 23);
        assert_eq!(size.cols, 80);
        assert_eq!(size.rows, 24);
        assert_eq!(size.pixel_width, 800, "ws_xpixel = cols * cell_w");
        assert_eq!(size.pixel_height, 552, "ws_ypixel = rows * cell_h");
        let tiny = pty_size(80, 24, 0, 0);
        assert_eq!(tiny.pixel_width, 80);
        assert_eq!(tiny.pixel_height, 24);
    }

    #[test]
    fn a_plain_shell_pane_is_not_log_backed() {
        let runtime = MuxRuntime::spawn("/bin/sh", &[], 8, 4).expect("test mux runtime");
        let pane = runtime.focused_id();
        assert!(!runtime.is_log_backed(pane));
    }

    fn feed_alt_lines(emulator: &mut Emulator, count: usize) {
        let _ = emulator.feed(b"\x1b[?1049h\x1b[H");
        for i in 1..=count {
            let _ = emulator.feed(format!("line-{i:03}\r\n").as_bytes());
        }
    }

    #[test]
    fn alt_retention_is_off_by_default_and_opt_in_at_spawn() {
        // B1: the host must be able to turn retention off. Default spawns
        // keep the classic live-only alt view; the flag opts in.
        for retain in [false, true] {
            let mut runtime = MuxRuntime::spawn_with_geom(
                "/bin/sh",
                &[],
                80,
                24,
                HostGeom::tight(1, 1),
                false,
                retain,
                None,
            )
            .expect("test mux runtime");
            let pane = runtime.focused_id();
            let pane_runtime = runtime.panes.get_mut(&pane).expect("focused pane");
            feed_alt_lines(&mut pane_runtime.emulator, 30);
            let depth = pane_runtime.emulator.screen().max_view_scroll();
            assert_eq!(depth == 0, !retain, "retain={retain} depth={depth}");
            if retain {
                assert!(depth > 0, "opt-in must retain alt scrollback");
            }
        }
    }

    #[test]
    fn live_alt_retention_updates_background_and_future_panes() {
        let mut runtime = MuxRuntime::spawn_with_geom(
            "/bin/sh",
            &[],
            80,
            24,
            HostGeom::tight(1, 1),
            false,
            false,
            None,
        )
        .unwrap();
        let first = runtime.focused_id();
        runtime.new_tab("/bin/sh", &[]).unwrap();
        let second = runtime.focused_id();
        assert_ne!(first, second);
        runtime.set_alt_screen_scrollback(true);
        runtime.new_tab("/bin/sh", &[]).unwrap();
        for pane in runtime.panes.values_mut() {
            feed_alt_lines(&mut pane.emulator, 30);
            assert!(
                pane.emulator.screen().max_view_scroll() > 0,
                "active/background/new pane retains alt history"
            );
        }
        runtime.set_alt_screen_scrollback(false);
        runtime.new_tab("/bin/sh", &[]).unwrap();
        for pane in runtime.panes.values_mut() {
            let _ = pane.emulator.feed(b"\x1bc");
            feed_alt_lines(&mut pane.emulator, 30);
            assert_eq!(
                pane.emulator.screen().max_view_scroll(),
                0,
                "disabled retention applies to every pane"
            );
        }
    }

    #[test]
    fn take_pane_damage_returns_and_clears_damage_without_a_window() {
        let mut runtime = MuxRuntime::spawn("sh", &[], 4, 2).expect("test mux runtime");
        let pane = runtime.focused_id();
        let _ = runtime.focused_mut().emulator.feed(b"X");

        let damage = runtime.take_pane_damage();
        let pane_damage = damage.get(&pane).expect("focused pane damage");
        assert!(pane_damage.dirty_cell_count() > 0);

        let drained = runtime.take_pane_damage();
        let drained_damage = drained.get(&pane).expect("focused pane damage");
        assert_eq!(drained_damage.dirty_cell_count(), 0);
        assert!(drained_damage.scroll_events().is_empty());
    }

    fn visible_text(pane: &PaneRuntime) -> String {
        pane.emulator
            .screen()
            .viewport_range()
            .map(|range| pane.emulator.screen().extract_text(range))
            .unwrap_or_default()
    }

    fn drain_until(runtime: &mut MuxRuntime, needle: &str) {
        let deadline = Instant::now() + Duration::from_secs(6);
        while Instant::now() < deadline {
            let _ = runtime.drain_all();
            if runtime
                .panes
                .values()
                .any(|pane| visible_text(pane).contains(needle))
            {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for {needle:?}");
    }

    #[test]
    fn large_linked_pane_shares_cached_uri_storage() {
        let shell = if cfg!(windows) { "cmd.exe" } else { "/bin/sh" };
        let mut runtime = MuxRuntime::spawn(shell, &[], 80, 24).unwrap();
        let pane = runtime.focused_mut();
        pane.emulator.resize(512, 256);
        let prefix = "https://example.invalid/";
        let uri = format!("{prefix}{}", "x".repeat(2048 - prefix.len()));
        let mut output = format!("\x1b]8;;{uri}\x1b\\").into_bytes();
        output.extend(std::iter::repeat_n(b'x', 512 * 256));
        pane.emulator.feed(&output);
        assert!(pane.refresh_log_grid());
        let links: Vec<_> = pane
            .log_grid
            .iter()
            .flatten()
            .map(|cell| cell.hyperlink.as_ref().expect("linked cell"))
            .collect();
        assert_eq!(links.len(), 131_072);
        assert!(links.iter().all(|link| link.as_ref() == uri));
        let allocations: HashSet<_> = links.iter().map(|link| link.as_ptr()).collect();
        assert_eq!(
            allocations.len(),
            1,
            "one allocation for one URI across the pane"
        );
        drop(links);
        let other_uri = "https://example.invalid/other";
        pane.emulator
            .feed(format!("\x1b[H\x1b]8;;{other_uri}\x1b\\y\x1b]8;;\x1b\\").as_bytes());
        assert!(pane.refresh_log_grid());
        assert_eq!(pane.log_grid[0][0].hyperlink.as_deref(), Some(other_uri));
        assert_eq!(pane.log_grid[0][1].hyperlink.as_deref(), Some(uri.as_str()));
        assert_eq!(pane.log_hyperlinks.len(), 2);
        pane.emulator.resize(1, 1);
        assert!(pane.refresh_log_grid());
        assert_eq!(pane.log_hyperlinks.len(), 1);
        pane.emulator.feed(b"\x1bc");
        assert!(pane.refresh_log_grid());
        assert!(pane.log_hyperlinks.is_empty());
    }

    #[test]
    fn attached_identical_output_does_not_request_a_redraw() {
        let mut runtime = MuxRuntime::spawn("sh", &[], 80, 24).expect("test mux runtime");
        let pane = runtime.focused_mut();
        let _ = pane.emulator.feed(b"\x1b[Hready> \x1b[H");
        let _ = pane.emulator.take_damage();
        pane.last_content_epoch = pane.emulator.screen().content_epoch();
        for (bytes, expected_dirty) in [
            (b"\x1b[Hready> \x1b[H".as_slice(), false),
            (b"\x1b[H\x1b[2Kready> \x1b[H".as_slice(), false),
            (b"\x1b[Hbusy>  \x1b[H".as_slice(), true),
            (b"\x1b[H\x1b[2Kbusy>  \x1b[H".as_slice(), false),
            (
                b"\x1b[H\x1b]8;;https://example.invalid/a\x1b\\busy>  \x1b]8;;\x1b\\\x1b[H"
                    .as_slice(),
                true,
            ),
            (
                b"\x1bc\x1b]8;;https://example.invalid/b\x1b\\busy>  \x1b]8;;\x1b\\\x1b[H"
                    .as_slice(),
                true,
            ),
        ] {
            pane.pending_log_batch = Some(PendingLogBatch {
                snapshot_ansi: None,
                snapshot_offset: 0,
                events: vec![prismattyc_mux::PaneLogFrame {
                    seq: 1,
                    event: prismattyc_mux::PaneEvent::Output {
                        bytes: bytes.to_vec(),
                    },
                }]
                .into(),
                event_offset: 0,
                replay_through: 0,
                reservation: attach_log::HostReservation::empty(),
                counters: attach_log::PolicyCounters::default(),
                event_count: 1,
            });
            let (dirty, content_changed, more) =
                pane.drain_log(Some(Instant::now() + Duration::from_secs(1)));
            assert_eq!(dirty, expected_dirty);
            assert_eq!(content_changed, expected_dirty);
            assert!(!more);
            assert!(pane.pending_log_batch.is_none());
            let _ = pane.emulator.take_damage();
        }
        assert!(visible_text(pane).starts_with("busy>"));
    }

    #[test]
    fn oversized_log_output_resumes_in_bounded_units_and_holds_batch() {
        let mut runtime = MuxRuntime::spawn("sh", &[], 80, 24).expect("test mux runtime");
        let pane = runtime.focused_mut();
        let mut bytes = vec![b'A'; 100_000];
        bytes.extend_from_slice(b"\nLOG_BATCH_FINAL_MARKER\n");
        pane.pending_log_batch = Some(PendingLogBatch {
            snapshot_ansi: None,
            snapshot_offset: 0,
            events: vec![prismattyc_mux::PaneLogFrame {
                seq: 1,
                event: prismattyc_mux::PaneEvent::Output { bytes },
            }]
            .into(),
            event_offset: 0,
            replay_through: 0,
            reservation: attach_log::HostReservation::empty(),
            counters: attach_log::PolicyCounters::default(),
            event_count: 1,
        });

        let (dirty, _, more) = pane.drain_log(Some(Instant::now() + Duration::from_secs(1)));
        assert!(dirty);
        assert!(more, "the first drain stops at its bounded work-unit cap");
        assert!(
            pane.pending_log_batch.is_some(),
            "batch stays owned between turns"
        );
        assert_eq!(pane.policy_batches, 0, "counters wait for batch completion");

        let (_, _, more) = pane.drain_log(Some(Instant::now() + Duration::from_secs(1)));
        assert!(!more);
        assert!(pane.pending_log_batch.is_none());
        assert_eq!(pane.policy_batches, 1);
        let rendered: String = visible_text(pane)
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .collect();
        assert!(rendered.contains("LOG_BATCH_FINAL_MARKER"));
    }

    fn restored_emulator(marker: &str) -> Box<Emulator> {
        let mut emulator = Emulator::new(80, 24, MAX_SCROLLBACK);
        for line in 0..200 {
            let text = if line == 0 {
                marker.to_string()
            } else {
                format!("restored line {line}")
            };
            emulator.feed(format!("{text}\r\n").as_bytes());
        }
        Box::new(emulator)
    }

    fn scrollback_contains(pane: &PaneRuntime, needle: &str) -> bool {
        pane.emulator
            .screen()
            .export_state()
            .scrollback
            .iter()
            .any(|row| row.text.contains(needle))
    }

    #[test]
    fn expired_log_deadline_defers_restore_swap() {
        let mut runtime = MuxRuntime::spawn("sh", &[], 80, 24).expect("test mux runtime");
        let (tx, rx) = mpsc::channel();
        tx.send(LogMessage::RestoreReady {
            through_seq: 7,
            restored: Ok(restored_emulator("RESTORE_SWAP_MARKER")),
            reservations: Vec::new(),
        })
        .unwrap();
        let pane = runtime.focused_mut();
        pane.log = Some(attach_log::LogPane::from_events_for_test(1, rx));

        let (dirty, _, more) = pane.drain_log(Some(Instant::now() - Duration::from_millis(1)));
        assert!(!dirty, "an expired deadline must not apply the swap");
        assert!(more, "the deferred swap must be carried to a later turn");
        assert_eq!(pane.restore_state_seq, None);
        assert!(
            !scrollback_contains(pane, "RESTORE_SWAP_MARKER"),
            "restored history must not land before its budgeted turn"
        );

        let (dirty, _, more) = pane.drain_log(Some(Instant::now() + Duration::from_secs(1)));
        assert!(dirty);
        assert!(!more);
        assert_eq!(pane.restore_state_seq, Some(7));
        assert!(
            scrollback_contains(pane, "RESTORE_SWAP_MARKER"),
            "the budgeted turn applies the deferred swap"
        );
        drop(tx);
    }

    #[test]
    fn restore_swap_and_oversized_replay_apply_across_budgeted_passes() {
        let mut runtime = MuxRuntime::spawn("sh", &[], 80, 24).expect("test mux runtime");
        let (tx, rx) = mpsc::channel();
        // Mirror production: the ready emulator is built off this thread and
        // handed over whole, so the drain side never decodes or imports.
        let worker = thread::spawn(move || restored_emulator("RESTORED_HISTORY_MARKER"));
        tx.send(LogMessage::RestoreReady {
            through_seq: 3,
            restored: Ok(worker.join().unwrap()),
            reservations: Vec::new(),
        })
        .unwrap();
        let mut bytes = vec![b'B'; 100_000];
        bytes.extend_from_slice(b"\nREPLAY_FINAL_MARKER\n");
        tx.send(LogMessage::Batch {
            snapshot: None,
            events: vec![prismattyc_mux::PaneLogFrame {
                seq: 4,
                event: prismattyc_mux::PaneEvent::Output { bytes },
            }],
            replay_through: 3,
            reservation: attach_log::HostReservation::empty(),
            counters: attach_log::PolicyCounters::default(),
        })
        .unwrap();
        let pane = runtime.focused_mut();
        pane.log = Some(attach_log::LogPane::from_events_for_test(1, rx));

        // Use the fixed per-pass work cap so scheduling cannot expire the test's budget.
        let (_, _, more) = pane.drain_log(None);
        assert!(more, "one budgeted pass cannot finish the oversized replay");
        assert_eq!(
            pane.restore_state_seq,
            Some(3),
            "the swap itself is one unit"
        );
        assert!(
            scrollback_contains(pane, "RESTORED_HISTORY_MARKER"),
            "restored history lands with the swap, ahead of the replay tail"
        );
        assert!(
            !visible_text(pane)
                .chars()
                .filter(|ch| !ch.is_whitespace())
                .collect::<String>()
                .contains("REPLAY_FINAL_MARKER"),
            "the replay tail waits for later budgeted passes"
        );

        let mut passes = 0;
        loop {
            passes += 1;
            assert!(passes <= 20, "budgeted passes must make progress");
            let (_, _, more) = pane.drain_log(None);
            if !more {
                break;
            }
        }
        assert!(pane.pending_log_batch.is_none());
        let rendered: String = visible_text(pane)
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .collect();
        assert!(rendered.contains("REPLAY_FINAL_MARKER"));
        drop(tx);
    }

    #[test]
    #[cfg(unix)]
    fn expired_pty_drain_deadline_yields_and_next_turn_delivers_output() {
        let args = vec![
            "-c".to_string(),
            "printf 'DRAIN_BUDGET_MARKER\\n'; exec sleep 2".to_string(),
        ];
        let mut runtime = MuxRuntime::spawn("/bin/sh", &args, 80, 24).unwrap();
        let (dirty, more) = runtime.drain_all_until(Instant::now() - Duration::from_millis(1));
        assert!(!dirty, "an expired deadline must not parse pane output");
        assert!(more, "unvisited PTY work must be carried to a later turn");

        let pane = runtime.focused_id();
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            let _ = runtime.drain_all_until(Instant::now() + Duration::from_millis(2));
            if visible_text(&runtime.panes[&pane]).contains("DRAIN_BUDGET_MARKER") {
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
        panic!("output deferred by the expired deadline was not delivered on a later turn");
    }

    /// A local pane answers color queries with the palette the window sets,
    /// not the built-in default.
    #[test]
    #[cfg(unix)]
    fn local_pane_color_query_uses_the_window_palette() {
        let script = r#"stty -echo -icanon min 1 time 0
            terminator=$(printf "\007")
            printf "\033]11;?\007\033]4;1;?\007"
            for name in BG ANSI1; do
                IFS= read -r -d "$terminator" reply
                printf "%s=%s\n" "$name" "${reply##*;}"
            done
            exec sleep 2"#;
        let args = vec!["-c".to_string(), script.to_string()];
        let mut runtime = MuxRuntime::spawn("/bin/bash", &args, 80, 24).unwrap();
        let mut ansi = ColorQueryPalette::default().ansi;
        ansi[1] = [0x0a, 0x0b, 0x0c];
        let palette = ColorQueryPalette {
            ansi,
            background: [0x21, 0x43, 0x65],
            ..ColorQueryPalette::default()
        };
        runtime.set_color_query_palette(palette);
        let pane = runtime.focused_id();
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut text = String::new();
        while Instant::now() < deadline {
            let _ = runtime.drain_all_until(Instant::now() + Duration::from_millis(20));
            text = visible_text(&runtime.panes[&pane]);
            if text.contains("BG=rgb:2121/4343/6565") && text.contains("ANSI1=rgb:0a0a/0b0b/0c0c") {
                return;
            }
        }
        panic!("the pane did not get the window palette: {text:?}");
    }

    #[test]
    #[cfg(unix)]
    fn budgeted_drain_uses_remaining_time_for_more_than_one_chunk_batch() {
        let mut runtime = MuxRuntime::spawn(EMPTY_SPACE_PROGRAM, &[], 80, 24).unwrap();
        let pane = runtime.focused_id();
        let (sender, receiver) = mpsc::sync_channel(16);
        let mut bytes = vec![b'x'; 70_000];
        bytes.extend_from_slice(b"\r\nDRAIN_BATCH_FINAL_MARKER\r\n");
        for chunk in bytes.chunks(8192) {
            sender.send(Ok(chunk.to_vec())).unwrap();
        }
        let focused = runtime.panes.get_mut(&pane).unwrap();
        focused.from_pty_rx = Some(receiver);
        focused.child_alive = true;
        focused.placeholder = None;

        let (dirty, more) = runtime.drain_all_until(Instant::now() + Duration::from_secs(2));

        assert!(
            dirty,
            "PTY data buffered before the deadline must be parsed"
        );
        assert!(
            visible_text(&runtime.panes[&pane]).contains("DRAIN_BATCH_FINAL_MARKER"),
            "one deadline must allow more than the first eight-chunk batch"
        );
        assert!(
            !more,
            "the buffered PTY output must drain before the deadline"
        );
        assert!(
            runtime.panes[&pane].child_alive,
            "the queue must stay connected"
        );
        drop(sender);
    }

    #[test]
    #[cfg(unix)]
    fn budgeted_round_robin_delivers_hidden_pane_bell_and_unseen_badge() {
        let args = vec![
            "-c".to_string(),
            "exec /usr/bin/python3 -c 'import os, time; os.write(1, b\"x\" * 65536); time.sleep(2)'".to_string(),
        ];
        let mut runtime = MuxRuntime::spawn("/bin/sh", &args, 80, 24).unwrap();
        let busy_pane = runtime.focused_id();
        let bell_args = vec!["-c".to_string(), "printf '\\007'; exec sleep 2".to_string()];
        runtime.new_tab("/bin/sh", &bell_args).unwrap();
        let bell_pane = runtime.focused_id();
        runtime.select_tab(0).unwrap();
        assert!(runtime.focus(busy_pane));
        assert_ne!(runtime.focused_id(), bell_pane);

        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            let _ = runtime.drain_all_until(Instant::now() + Duration::from_millis(8));
            let bells = runtime.take_pending_bells();
            if bells.contains(&bell_pane) {
                assert!(runtime.panes[&bell_pane].unseen_output);
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
        panic!("budgeted drains did not deliver the hidden pane bell and unseen badge");
    }

    /// Drain until one specific pane shows `needle`.
    ///
    /// Prefer this over [`drain_until`] when the awaited text is produced by a
    /// command whose typed form the shell echoes back: an `any pane` marker
    /// match can fire on the echoed command line before the command's real
    /// output (e.g. `stty size`) reaches the screen, so wait for the output
    /// itself in the pane that runs it.
    #[cfg(unix)]
    fn drain_pane_until(runtime: &mut MuxRuntime, pane: PaneId, needle: &str) {
        let deadline = Instant::now() + Duration::from_secs(6);
        while Instant::now() < deadline {
            let _ = runtime.drain_all();
            if runtime
                .panes
                .get(&pane)
                .is_some_and(|pane| visible_text(pane).contains(needle))
            {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!(
            "timed out waiting for {needle:?} in pane {pane}: {:?}",
            runtime.panes.get(&pane).map(visible_text)
        );
    }

    /// Drain a pane without sending input. Policy seam assertions must remain
    /// valid after an idle host has had at least two seconds to poll.
    #[cfg(unix)]
    fn idle_for(runtime: &mut MuxRuntime, duration: Duration) {
        assert!(
            duration >= Duration::from_secs(2),
            "host-state assertions require at least two seconds of idle time"
        );
        let deadline = Instant::now() + duration;
        while Instant::now() < deadline {
            let _ = runtime.drain_all();
            thread::sleep(Duration::from_millis(25));
        }
    }

    #[cfg(unix)]
    fn drain_title_until(runtime: &mut MuxRuntime, pane: PaneId, expected: &str) {
        let deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < deadline {
            let _ = runtime.drain_all();
            if runtime.pane_title(pane) == Some(expected) {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!(
            "timed out waiting for title {expected:?}, got {:?}",
            runtime.pane_title(pane)
        );
    }

    #[cfg(unix)]
    struct PrivateMuxServer {
        child: Child,
        socket: PathBuf,
        data: PathBuf,
    }

    #[cfg(unix)]
    impl Drop for PrivateMuxServer {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = std::fs::remove_file(&self.socket);
            let _ = std::fs::remove_dir_all(&self.data);
        }
    }

    #[cfg(unix)]
    fn mux_binary(name: &str) -> PathBuf {
        crate::test_support::mux_bin_dir().join(prismattyc_mux::platform::executable_name(name))
    }

    #[cfg(unix)]
    fn private_mux_server() -> PrivateMuxServer {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("prismattyc-host-seam-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&root).expect("create private mux test directory");
        prismattyc_mux::platform::secure_directory(&root)
            .expect("secure private mux test directory");
        let socket = root.join("pmuxd.sock");
        let data = root.join("data");
        std::fs::create_dir_all(&data).expect("create private mux data directory");
        let pmuxd = mux_binary("pmuxd");
        let mut command = Command::new(pmuxd);
        for key in [
            "PMUX_SOCKET",
            "PMUX_PANE_LOG",
            "PRISMATTYC_PANE_ID",
            "PMUX_SPACE",
        ] {
            command.env_remove(key);
        }
        let mut guard = PrivateMuxServer {
            child: prismattyc_process::spawn(
                command
                    .arg("--socket")
                    .arg(&socket)
                    .args(["--", "/bin/sh", "-c", "exec sleep 999"])
                    .env("XDG_DATA_HOME", &data)
                    .env("XDG_CONFIG_HOME", &data)
                    .env("PMUX_SESSION_AGENTS", data.join("session-agents.json"))
                    .stdout(Stdio::null())
                    .stderr(Stdio::null()),
            )
            .expect("spawn target/debug/pmuxd; build prismattyc-mux first"),
            socket: socket.clone(),
            data: root,
        };
        // The socket file appears when pmuxd binds it, a moment before it
        // listens; wait until a client is accepted.
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if std::os::unix::net::UnixStream::connect(&socket).is_ok() {
                return guard;
            }
            if let Some(status) = guard.child.try_wait().expect("poll private pmuxd") {
                panic!(
                    "private pmuxd exited with {status} before accepting on {}",
                    socket.display()
                );
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("private pmuxd did not accept on {}", socket.display());
    }

    #[cfg(unix)]
    fn create_scrollback_session(server: &PrivateMuxServer, name: &str) {
        let script = "printf 'PERSISTED_SCROLLBACK_MARKER\\n'; for i in $(seq 1 100); do printf 'scroll line %03d\\n' \"$i\"; done; exec cat";
        let output = prismattyc_process::spawn(
            prismattyc_process::capture_command(mux_binary("pmux"))
                .arg("--socket")
                .arg(&server.socket)
                .args(["new", "--no-attach", name, "--", "/bin/sh", "-c", script]),
        )
        .and_then(std::process::Child::wait_with_output)
        .expect("start scrollback fixture session");
        assert!(output.status.success(), "start session: {output:?}");
    }

    #[cfg(unix)]
    fn log_runtime(server: &PrivateMuxServer, name: &str) -> MuxRuntime {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        // These tests check the synchronous promotion that the
        // `PRISMATTYC_ASYNC_PANE_CONNECT=0` opt-out keeps; the async path
        // has its own tests.
        runtime.set_async_connect(false);
        let pane = runtime.focused_id();
        assert!(runtime
            .promote_to_log_replica(pane, name, name, &server.socket, None)
            .unwrap());
        runtime
    }

    #[cfg(unix)]
    fn has_scrollback(runtime: &mut MuxRuntime, marker: &str) -> bool {
        runtime.drain_all();
        runtime
            .focused_mut()
            .emulator
            .export_state()
            .is_ok_and(|state| {
                state
                    .screen
                    .scrollback
                    .iter()
                    .any(|row| row.text.contains(marker))
            })
    }

    #[cfg(unix)]
    fn wait_for_scrollback(runtime: &mut MuxRuntime, marker: &str) {
        let deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < deadline {
            if has_scrollback(runtime, marker) {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("pane scrollback did not contain {marker:?}");
    }

    #[cfg(unix)]
    #[test]
    fn app_restart_reopens_full_pane_scrollback() {
        let server = private_mux_server();
        create_scrollback_session(&server, "app-restart-history");

        let mut before_restart = log_runtime(&server, "app-restart-history");
        wait_for_scrollback(&mut before_restart, "PERSISTED_SCROLLBACK_MARKER");
        drop(before_restart);

        let mut after_restart = log_runtime(&server, "app-restart-history");
        wait_for_scrollback(&mut after_restart, "PERSISTED_SCROLLBACK_MARKER");
    }

    #[cfg(unix)]
    #[test]
    fn reopening_window_restores_full_pane_scrollback() {
        let server = private_mux_server();
        create_scrollback_session(&server, "window-reopen-history");

        let mut existing_window = log_runtime(&server, "window-reopen-history");
        wait_for_scrollback(&mut existing_window, "PERSISTED_SCROLLBACK_MARKER");

        let mut reopened_window = log_runtime(&server, "window-reopen-history");
        wait_for_scrollback(&mut reopened_window, "PERSISTED_SCROLLBACK_MARKER");
    }

    #[cfg(unix)]
    #[test]
    fn pane_resize_keeps_full_scrollback() {
        let server = private_mux_server();
        create_scrollback_session(&server, "resize-history");

        let mut runtime = log_runtime(&server, "resize-history");
        wait_for_scrollback(&mut runtime, "PERSISTED_SCROLLBACK_MARKER");
        runtime.focused_mut().resize_guest(48, 16).unwrap();

        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            runtime.drain_all();
            let state = runtime
                .focused_mut()
                .emulator
                .export_state()
                .expect("resized pane state");
            let has_marker = state
                .screen
                .scrollback
                .iter()
                .any(|row| row.text.contains("PERSISTED_SCROLLBACK_MARKER"));
            if state.screen.columns == 48 && state.screen.rows == 16 && has_marker {
                break;
            }
            assert!(Instant::now() < deadline, "resize lost pane history");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[cfg(unix)]
    fn shell_quote(value: &Path) -> String {
        format!("'{}'", value.to_string_lossy().replace('\'', "'\\''"))
    }

    #[cfg(unix)]
    fn real_attach_command(socket: &Path) -> String {
        let attach = mux_binary("pmux-attach");
        format!(
            "{} --socket {} --session default --watch & wait",
            shell_quote(&attach),
            shell_quote(socket)
        )
    }

    #[cfg(unix)]
    #[test]
    fn real_nested_attach_promotes_to_a_log_replica() {
        let server = private_mux_server();
        let command = real_attach_command(&server.socket);
        let mut runtime = MuxRuntime::spawn("/bin/sh", &["-c".into(), command], 80, 24).unwrap();
        // The synchronous promotion; `async_real_nested_attach_*` covers the default.
        runtime.set_async_connect(false);
        let pane = runtime.focused_id();
        let root = runtime.panes[&pane]
            .child_pid()
            .expect("fixture shell has a process id");
        let mut adopted = crate::attach_adopt::Adopted::default();
        let directory = crate::attach_log::session_directory_at(&server.socket);
        assert!(
            !directory.is_empty(),
            "private pmuxd must expose its default session"
        );
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            let _ = runtime.drain_all();
            let _ = crate::attach_adopt::adopt_candidates(
                &mut runtime,
                &mut adopted,
                &[(pane, root)],
                &server.socket,
                &directory,
            );
            if runtime.is_log_backed(pane) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "real pmux-attach was not promoted below pane root {root}"
            );
            thread::sleep(Duration::from_millis(25));
        }
        let session_id = runtime
            .attach_session_of(pane)
            .expect("promoted replica keeps its session id")
            .to_string();
        let session_name = runtime
            .attach_name_of(pane)
            .expect("promoted replica keeps its session name")
            .to_string();
        idle_for(&mut runtime, Duration::from_secs(2));
        assert_eq!(runtime.attach_name_of(pane), Some(session_name.as_str()));
        assert_eq!(runtime.attach_session_of(pane), Some(session_id.as_str()));
        assert!(
            runtime.is_log_backed(pane),
            "bash → pmux-attach must become a log replica"
        );
        assert!(
            adopted.by_pane.is_empty(),
            "a promoted replica is not an adopted nested attach"
        );
        assert!(
            runtime.panes[&pane].child_pid().is_none(),
            "promote must kill the nested PTY child"
        );
        let gone = crate::attach_adopt::clear_gone(&mut runtime, &mut adopted, &[pane]);
        assert!(gone.is_empty(), "a replica mark must survive idle");
        assert_eq!(runtime.attach_session_of(pane), Some(session_id.as_str()));
    }

    fn async_pane_runtime_with(
        pane: PaneId,
        connect: impl FnOnce() -> Result<attach_log::LogConnection> + Send + 'static,
        space_id: Option<&str>,
        target_pane: Option<u64>,
        fallback_program: &str,
    ) -> PaneRuntime {
        PaneRuntime::spawn_connecting(
            "mail".into(),
            connect,
            space_id.map(str::to_owned),
            target_pane,
            PtyFallback {
                pane,
                program: fallback_program.into(),
                child_args: Vec::new(),
                cwd: None,
            },
            80,
            24,
            Experimental::default(),
            false,
            None,
            1,
            1,
        )
        .unwrap()
    }

    fn async_pane_runtime_on(
        pane: PaneId,
        connect: impl FnOnce() -> Result<attach_log::LogConnection> + Send + 'static,
        space_id: Option<&str>,
    ) -> PaneRuntime {
        async_pane_runtime_with(pane, connect, space_id, None, "/bin/sh")
    }

    fn async_pane_runtime(
        connect: impl FnOnce() -> Result<attach_log::LogConnection> + Send + 'static,
        space_id: Option<&str>,
    ) -> PaneRuntime {
        let pane = MuxRuntime::spawn("/bin/sh", &[], 80, 24)
            .unwrap()
            .focused_id();
        async_pane_runtime_on(pane, connect, space_id)
    }

    fn drain_runtime_until(runtime: &mut PaneRuntime, done: impl Fn(&PaneRuntime) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < deadline {
            let _ = runtime.drain();
            if done(runtime) {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out; screen: {:?}", visible_text(runtime));
    }

    #[cfg(unix)]
    #[test]
    fn async_open_paints_connecting_without_waiting_then_becomes_a_replica() {
        let server = private_mux_server();
        create_scrollback_session(&server, "async-open");
        let (release, gate) = mpsc::channel::<()>();
        let socket = server.socket.clone();
        let started = Instant::now();
        let mut runtime = async_pane_runtime(
            move || {
                gate.recv_timeout(Duration::from_secs(10))?;
                attach_log::LogConnection::open_on(&socket, "async-open")
            },
            None,
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "spawn waited on the blocked connect"
        );
        assert!(
            !runtime.drain().0,
            "nothing to repaint before the connect lands"
        );
        assert!(runtime.log.is_none());
        assert!(visible_text(&runtime).contains("Connecting"));
        assert!(runtime.child_alive && runtime.placeholder.is_none());

        // Typed while connecting: delivered to the session once it connects.
        runtime
            .to_child_tx
            .send(ChildWrite {
                bytes: b"TYPED_WHILE_CONNECTING\n".to_vec(),
                capability_grant: None,
                paste: None,
            })
            .unwrap();
        release.send(()).unwrap();
        drain_runtime_until(&mut runtime, |runtime| {
            runtime.log.is_some() && visible_text(runtime).contains("TYPED_WHILE_CONNECTING")
        });
        assert!(!visible_text(&runtime).contains("Connecting"));
    }

    #[cfg(unix)]
    fn signal_server(server: &PrivateMuxServer, signal: &str) {
        let status = prismattyc_process::status(
            Command::new("kill")
                .arg(signal)
                .arg(server.child.id().to_string()),
        )
        .expect("run kill");
        assert!(status.success(), "kill {signal} pmuxd");
    }

    /// Plan row 7: with pmuxd unresponsive, opening 8 panes must not put a
    /// socket wait on the main thread. A blocking connect holds the thread
    /// for the 2 s request timeout, so a step over 250 ms means a socket
    /// wait; healthy steps take well under a millisecond (a tighter bound
    /// flakes when the whole suite loads the machine). The connects time out
    /// on their workers and the panes report the failure.
    #[cfg(unix)]
    #[test]
    fn opening_eight_panes_against_a_stopped_pmuxd_never_stalls_the_main_thread() {
        const BUDGET: Duration = Duration::from_millis(250);
        let server = private_mux_server();
        create_scrollback_session(&server, "async-stopped");
        signal_server(&server, "-STOP");
        let pane = MuxRuntime::spawn("/bin/sh", &[], 80, 24)
            .unwrap()
            .focused_id();
        let mut slowest = Duration::ZERO;
        let mut panes = Vec::new();
        for _ in 0..8 {
            let socket = server.socket.clone();
            let started = Instant::now();
            panes.push(async_pane_runtime_on(
                pane,
                move || attach_log::LogConnection::open_on(&socket, "async-stopped"),
                Some("space-1"),
            ));
            slowest = slowest.max(started.elapsed());
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while panes.iter().any(|pane| pane.placeholder.is_none()) {
            assert!(Instant::now() < deadline, "connects never gave up");
            for pane in &mut panes {
                let started = Instant::now();
                let _ = pane.drain();
                slowest = slowest.max(started.elapsed());
            }
            thread::sleep(Duration::from_millis(5));
        }
        signal_server(&server, "-CONT");
        assert!(
            slowest < BUDGET,
            "a main-thread step took {slowest:?} with pmuxd stopped"
        );
    }

    #[test]
    fn async_open_failure_without_a_space_falls_back_to_a_pty_child() {
        let mut runtime = async_pane_runtime(|| anyhow::bail!("daemon unavailable"), None);
        drain_runtime_until(&mut runtime, |runtime| runtime.session.is_some());
        assert!(runtime.log.is_none() && runtime.placeholder.is_none());
        assert!(runtime.child_alive);
        assert!(
            runtime.child_pid().is_some(),
            "the fallback must be a real child"
        );
    }

    #[test]
    fn async_open_failure_inside_a_space_shows_the_error() {
        let mut runtime = async_pane_runtime(
            || anyhow::bail!("session belongs to another Space"),
            Some("space-1"),
        );
        drain_runtime_until(&mut runtime, |runtime| runtime.placeholder.is_some());
        assert!(runtime.session.is_none() && runtime.log.is_none());
        assert!(!runtime.child_alive);
        let text = visible_text(&runtime);
        assert!(
            text.contains("session belongs to another Space"),
            "{text:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn async_promote_keeps_the_pty_until_the_replica_is_ready() {
        let server = private_mux_server();
        create_scrollback_session(&server, "async-promote");
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        runtime.set_async_connect(true);
        let pane = runtime.focused_id();
        let child = runtime.panes[&pane].child_pid().expect("pty child");
        runtime.mark_attach_session(pane, "async-promote".into(), "async-promote".into());
        assert!(
            !runtime
                .promote_to_log_replica(
                    pane,
                    "async-promote",
                    "async-promote",
                    &server.socket,
                    None
                )
                .unwrap(),
            "an async promote has not replaced the PTY yet"
        );
        assert!(
            !runtime.is_log_backed(pane),
            "the PTY keeps the pane until a drain applies the connect"
        );
        assert!(prismattyc_mux::procinfo::pid_alive(child));
        wait_for_scrollback(&mut runtime, "PERSISTED_SCROLLBACK_MARKER");
        assert!(runtime.is_log_backed(pane));
        assert!(runtime.panes[&pane].child_pid().is_none());
        assert!(
            !prismattyc_mux::procinfo::pid_alive(child),
            "promote must kill the nested PTY child"
        );
        assert_eq!(runtime.attach_name_of(pane), Some("async-promote"));
    }

    #[cfg(unix)]
    #[test]
    fn async_promote_does_not_replace_a_pane_whose_child_exited() {
        let server = private_mux_server();
        create_scrollback_session(&server, "async-exited");
        let mut runtime =
            MuxRuntime::spawn("/bin/sh", &["-c".into(), "exit 0".into()], 80, 24).unwrap();
        runtime.set_async_connect(true);
        let pane = runtime.focused_id();
        thread::sleep(Duration::from_millis(300));
        runtime.panes.get_mut(&pane).unwrap().child_alive = false;
        runtime
            .promote_to_log_replica(pane, "async-exited", "async-exited", &server.socket, None)
            .unwrap();
        let deadline = Instant::now() + Duration::from_millis(1500);
        while Instant::now() < deadline {
            let _ = runtime.drain_all();
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !runtime.is_log_backed(pane),
            "a finished pane must stay as it is"
        );
    }

    #[cfg(unix)]
    #[test]
    fn async_real_nested_attach_promotes_and_keeps_its_mark_after_the_old_attach_exits() {
        let server = private_mux_server();
        let command = real_attach_command(&server.socket);
        let mut runtime = MuxRuntime::spawn("/bin/sh", &["-c".into(), command], 80, 24).unwrap();
        runtime.set_async_connect(true);
        let pane = runtime.focused_id();
        let root = runtime.panes[&pane]
            .child_pid()
            .expect("fixture shell has a process id");
        let mut adopted = crate::attach_adopt::Adopted::default();
        let directory = crate::attach_log::session_directory_at(&server.socket);
        assert!(!directory.is_empty());
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            let _ = runtime.drain_all();
            if runtime.attach_session_of(pane).is_none() {
                let _ = crate::attach_adopt::adopt_candidates(
                    &mut runtime,
                    &mut adopted,
                    &[(pane, root)],
                    &server.socket,
                    &directory,
                );
            }
            if runtime.is_log_backed(pane) {
                break;
            }
            assert!(Instant::now() < deadline, "async promote never completed");
            thread::sleep(Duration::from_millis(25));
        }
        let session_id = runtime.attach_session_of(pane).unwrap().to_string();
        assert!(
            adopted.by_pane.contains_key(&pane),
            "the async path leaves the adopted mark for clear_gone to settle"
        );
        let settle = Instant::now() + Duration::from_secs(12);
        while !adopted.by_pane.is_empty() {
            let _ = runtime.drain_all();
            let gone = crate::attach_adopt::clear_gone(&mut runtime, &mut adopted, &[pane]);
            assert!(
                gone.is_empty(),
                "the replica is not a pane whose attach left"
            );
            if adopted.by_pane.is_empty() {
                break;
            }
            assert!(
                Instant::now() < settle,
                "adopted mark did not settle after async promote"
            );
            thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(runtime.attach_session_of(pane), Some(session_id.as_str()));
    }

    /// Start a real nested attach, stop pmuxd so the promote's connect waits,
    /// and return what the adoption needs. The returned pid is the attach.
    #[cfg(unix)]
    fn pending_real_promote(
        server: &PrivateMuxServer,
    ) -> (MuxRuntime, PaneId, u32, crate::attach_adopt::Adopted) {
        // The shell outlives the attach, like an interactive shell the user
        // detached from.
        let command = format!("{}; exec sleep 999", real_attach_command(&server.socket));
        let mut runtime = MuxRuntime::spawn("/bin/sh", &["-c".into(), command], 80, 24).unwrap();
        runtime.set_async_connect(true);
        let pane = runtime.focused_id();
        let root = runtime.panes[&pane].child_pid().expect("shell pid");
        let mut adopted = crate::attach_adopt::Adopted::default();
        let directory = crate::attach_log::session_directory_at(&server.socket);
        assert!(!directory.is_empty());
        signal_server(server, "-STOP");
        let deadline = Instant::now() + Duration::from_secs(12);
        while runtime.panes[&pane].connect.is_none() {
            let _ = crate::attach_adopt::adopt_candidates(
                &mut runtime,
                &mut adopted,
                &[(pane, root)],
                &server.socket,
                &directory,
            );
            assert!(Instant::now() < deadline, "promote never started");
            thread::sleep(Duration::from_millis(25));
        }
        let attach = adopted.by_pane[&pane];
        (runtime, pane, attach, adopted)
    }

    #[cfg(unix)]
    fn settle_without_promotion(runtime: &mut MuxRuntime, pane: PaneId) {
        let deadline = Instant::now() + Duration::from_millis(2500);
        while Instant::now() < deadline {
            let _ = runtime.drain_all();
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !runtime.is_log_backed(pane),
            "a promote for an ended adoption must not install"
        );
        assert!(
            runtime.panes[&pane].session.is_some() && runtime.panes[&pane].child_pid().is_some(),
            "the shell the user is in must survive"
        );
    }

    #[cfg(unix)]
    #[test]
    fn async_promote_is_dropped_when_the_nested_attach_is_killed_mid_connect() {
        let server = private_mux_server();
        let (mut runtime, pane, attach, mut adopted) = pending_real_promote(&server);
        let status =
            prismattyc_process::status(Command::new("kill").args(["-KILL", &attach.to_string()]))
                .unwrap();
        assert!(status.success());
        let deadline = Instant::now() + Duration::from_secs(5);
        while prismattyc_mux::procinfo::pid_alive(attach) {
            assert!(Instant::now() < deadline, "attach did not exit");
            thread::sleep(Duration::from_millis(10));
        }
        signal_server(&server, "-CONT");
        // The host's once-a-second adoption sweep has not run yet.
        settle_without_promotion(&mut runtime, pane);
        let gone = crate::attach_adopt::clear_gone(&mut runtime, &mut adopted, &[pane]);
        assert_eq!(gone, vec![pane]);
        assert_eq!(runtime.attach_session_of(pane), None);
    }

    #[cfg(unix)]
    #[test]
    fn async_promote_is_cancelled_when_the_adoption_ends() {
        let server = private_mux_server();
        let (mut runtime, pane, attach, _adopted) = pending_real_promote(&server);
        assert!(prismattyc_mux::procinfo::pid_alive(attach));
        runtime.clear_attach_session(pane);
        assert!(
            runtime.panes[&pane].connect.is_none(),
            "clearing the mark must cancel the pending promote"
        );
        signal_server(&server, "-CONT");
        settle_without_promotion(&mut runtime, pane);
        assert_eq!(runtime.attach_session_of(pane), None);
    }

    #[cfg(unix)]
    #[test]
    fn async_promote_is_dropped_when_a_new_adoption_replaced_the_one_it_started_for() {
        let server = private_mux_server();
        let (mut runtime, pane, attach, _adopted) = pending_real_promote(&server);
        assert!(prismattyc_mux::procinfo::pid_alive(attach));
        // The mark was cleared and set again for another session; the
        // pending connect belongs to the first adoption.
        runtime.mark_attach_session(pane, "another".into(), "another".into());
        signal_server(&server, "-CONT");
        settle_without_promotion(&mut runtime, pane);
        assert_eq!(runtime.attach_session_of(pane), Some("another"));
    }

    #[cfg(unix)]
    #[test]
    fn async_promote_does_not_replace_a_child_that_exited_before_the_next_drain() {
        let server = private_mux_server();
        create_scrollback_session(&server, "async-exit-order");
        let mut runtime =
            MuxRuntime::spawn("/bin/sh", &["-c".into(), "sleep 0.4".into()], 80, 24).unwrap();
        runtime.set_async_connect(true);
        let pane = runtime.focused_id();
        runtime.mark_attach_session(pane, "async-exit-order".into(), "async-exit-order".into());
        signal_server(&server, "-STOP");
        runtime
            .promote_to_log_replica(
                pane,
                "async-exit-order",
                "async-exit-order",
                &server.socket,
                None,
            )
            .unwrap();
        // The child exits and the connect finishes with no drain in between,
        // so the pane's cached state still says the child is alive.
        thread::sleep(Duration::from_millis(700));
        signal_server(&server, "-CONT");
        thread::sleep(Duration::from_millis(700));
        assert!(runtime.panes[&pane].child_alive, "no drain has run yet");
        let _ = runtime.drain_all();
        assert!(
            !runtime.is_log_backed(pane),
            "an exited child must not be replaced"
        );
    }

    #[cfg(unix)]
    #[test]
    fn queued_input_reaches_the_pty_fallback_when_the_connect_fails() {
        let (release, gate) = mpsc::channel::<()>();
        let pane = MuxRuntime::spawn("/bin/sh", &[], 80, 24)
            .unwrap()
            .focused_id();
        let mut runtime = async_pane_runtime_with(
            pane,
            move || {
                gate.recv_timeout(Duration::from_secs(10))?;
                anyhow::bail!("daemon unavailable")
            },
            None,
            None,
            "/bin/cat",
        );
        runtime
            .to_child_tx
            .send(ChildWrite {
                bytes: b"QUEUED_FOR_THE_PTY_CHILD\n".to_vec(),
                capability_grant: None,
                paste: None,
            })
            .unwrap();
        release.send(()).unwrap();
        drain_runtime_until(&mut runtime, |runtime| {
            runtime.session.is_some() && visible_text(runtime).contains("QUEUED_FOR_THE_PTY_CHILD")
        });
        assert!(runtime.log.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_connecting_open_reports_the_pane_it_targets() {
        let server = private_mux_server();
        create_scrollback_session(&server, "async-target");
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let pane = runtime.focused_id();
        let (release, gate) = mpsc::channel::<()>();
        let socket = server.socket.clone();
        runtime.panes.insert(
            pane,
            async_pane_runtime_with(
                pane,
                move || {
                    gate.recv_timeout(Duration::from_secs(10))?;
                    attach_log::LogConnection::open_on(&socket, "async-target")
                },
                None,
                Some(42),
                "/bin/sh",
            ),
        );
        runtime.mark_attach_session(pane, "async-target".into(), "async-target".into());
        assert_eq!(runtime.remote_pane_id(pane), Some(42));
        assert_eq!(
            runtime.pane_for_remote("async-target", Some(42)),
            Some(pane)
        );
        assert_eq!(runtime.pane_for_remote("async-target", Some(43)), None);
        assert_eq!(runtime.pane_for_remote("other", Some(42)), None);

        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        while !runtime.is_log_backed(pane) {
            let _ = runtime.drain_all();
            assert!(Instant::now() < deadline, "connect never landed");
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            runtime.remote_pane_id(pane),
            runtime.panes[&pane].log.as_ref().map(|log| log.pane_id),
            "a connected replica reports its own pane"
        );
    }

    #[cfg(unix)]
    #[test]
    fn real_osc_timer_respects_pin_until_idle_revert() {
        let script = r#"while :; do printf '\033]0;timer-zero\a'; sleep 0.25; printf '\033]2;timer-two\a'; sleep 0.25; done"#;
        let mut runtime =
            MuxRuntime::spawn("/bin/sh", &["-c".into(), script.into()], 80, 24).unwrap();
        let pane = runtime.focused_id();
        drain_title_until(&mut runtime, pane, "timer-zero");

        runtime.set_pane_title(pane, Some("manual".into()));
        idle_for(&mut runtime, Duration::from_secs(2));
        assert_eq!(runtime.pane_title(pane), Some("manual"));

        runtime.set_pane_title(pane, Some("   ".into()));
        idle_for(&mut runtime, Duration::from_secs(2));
        assert!(
            matches!(runtime.pane_title(pane), Some("timer-zero" | "timer-two")),
            "clearing a manual title must restore OSC titles: {:?}",
            runtime.pane_title(pane)
        );
    }

    #[test]
    fn unseen_v2_quiet_burst_badges_stream_does_not() {
        let now = Instant::now();
        let mut unseen = false;
        let mut last = None;
        let mut watch = false;
        apply_unseen_v2(&mut unseen, &mut last, &mut watch, now, false, true, false);
        assert!(unseen, "first unfocused output after idle badges");

        unseen = false;
        apply_unseen_v2(
            &mut unseen,
            &mut last,
            &mut watch,
            now + Duration::from_millis(10),
            false,
            true,
            false,
        );
        assert!(
            !unseen,
            "spinner/stream without a quiet gap must not re-badge"
        );

        apply_unseen_v2(
            &mut unseen,
            &mut last,
            &mut watch,
            now + QUIET_GAP + Duration::from_millis(20),
            false,
            true,
            false,
        );
        assert!(unseen, "quiet then burst badges");
    }

    #[test]
    fn unseen_v2_finish_while_away_and_bell() {
        let now = Instant::now();
        let mut unseen = false;
        let mut last = Some(now);
        let mut watch = true;
        apply_unseen_v2(
            &mut unseen,
            &mut last,
            &mut watch,
            now + Duration::from_millis(100),
            false,
            false,
            false,
        );
        assert!(!unseen, "still streaming: no finish badge yet");
        apply_unseen_v2(
            &mut unseen,
            &mut last,
            &mut watch,
            now + QUIET_GAP + Duration::from_millis(10),
            false,
            false,
            false,
        );
        assert!(unseen, "silence after unfocused stream badges once");
        assert!(!watch);

        unseen = false;
        apply_unseen_v2(&mut unseen, &mut last, &mut watch, now, false, false, true);
        assert!(unseen, "BEL on unfocused pane badges immediately");

        unseen = true;
        watch = true;
        apply_unseen_v2(&mut unseen, &mut last, &mut watch, now, true, false, true);
        assert!(!unseen, "focused pane never badges, including BEL");
        assert!(!watch);
    }

    #[test]
    fn unfocused_bel_badges_focused_bel_does_not() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let first = runtime.focused_id();
        let second = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        runtime.focus(first);
        runtime.panes.get_mut(&second).unwrap().unseen_output = false;
        let _ = runtime
            .panes
            .get_mut(&second)
            .unwrap()
            .emulator
            .feed(b"\x07");
        let _ = runtime.drain_all();
        assert!(runtime.panes[&second].unseen_output);
        runtime.focus(second);
        assert!(!runtime.panes[&second].unseen_output);
        let _ = runtime.focused_mut().emulator.feed(b"\x07");
        let _ = runtime.drain_all();
        assert!(!runtime.panes[&second].unseen_output);
    }

    #[cfg(unix)]
    #[test]
    fn attention_drains_sets_badge_and_focus_clears_without_touching_unseen() {
        // Keep the child quiet so unrelated shell prompts cannot race this
        // attention-only assertion and set the unseen-output badge.
        let mut runtime = MuxRuntime::spawn("/bin/cat", &[], 80, 24).unwrap();
        let first = runtime.focused_id();
        let second = runtime
            .split_focused("/bin/cat", &[], Axis::Horizontal, 0.5)
            .unwrap();
        runtime.focus(first);
        runtime.panes.get_mut(&second).unwrap().unseen_output = false;
        let _ = runtime
            .panes
            .get_mut(&second)
            .unwrap()
            .emulator
            .feed(b"\x1b]9;permission needed\x07");
        let _ = runtime.drain_all();
        let pending = runtime.take_pending_attentions();
        assert_eq!(pending, vec![(second, "permission needed".to_string())]);
        assert!(runtime.panes[&second].attention.is_some());
        assert!(!runtime.panes[&second].unseen_output);
        let tab = runtime.tab_infos().into_iter().next().unwrap();
        assert!(tab.attention);

        assert!(runtime.focus(second));
        assert!(runtime.panes[&second].attention.is_none());
        assert!(!runtime.panes[&second].unseen_output);
    }

    #[cfg(unix)]
    #[test]
    fn attention_clears_when_unfocused_pane_outputs_again() {
        let mut runtime = MuxRuntime::spawn("/bin/cat", &[], 80, 24).unwrap();
        let first = runtime.focused_id();
        let second = runtime
            .split_focused("/bin/cat", &[], Axis::Horizontal, 0.5)
            .unwrap();
        runtime.focus(first);
        let _ = runtime
            .panes
            .get_mut(&second)
            .unwrap()
            .emulator
            .feed(b"\x1b]9;permission needed\x07");
        let _ = runtime.drain_all();
        assert!(runtime.panes[&second].attention.is_some());
        runtime
            .panes
            .get(&second)
            .unwrap()
            .send_bytes(b"printf 'resumed\\n'\n".to_vec())
            .unwrap();
        for _ in 0..8 {
            let _ = runtime.drain_all();
            if runtime.panes[&second].attention.is_none() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(runtime.panes[&second].attention.is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn proc_stat_detects_zombie_state() {
        assert!(proc_state_is_zombie("123 (sh) Z 1 123 123"));
        assert!(!proc_state_is_zombie("123 (sh) S 1 123 123"));
        assert!(proc_state_is_zombie("9 (a b) Z 1"));
    }

    #[test]
    fn host_geometry_applies_outer_gap_and_inner_padding() {
        let geom = HostGeom {
            cell_w: 10,
            cell_h: 20,
            window_pad: 5,
            slack_x: 0,
            slack_y: 0,
            pane_gap: 5,
            rail_gap: 5,
            inner_pad: 5,
            top_chrome_px: 0,
            pane_header_px: 0,
            scrollbar_gutter_px: 8,
            rail_side: RailSide::Off,
            rail_px: 0,
            rail_chip_cols: 0,
            sidebar_px: 0,
            chrome: ChromeGeom::CLASSIC,
        };
        let rect = CellRect {
            col: 2,
            row: 1,
            cols: 10,
            rows: 5,
        };

        assert_eq!(geom.pane_slot_px(rect), (27, 27, 95, 95));
        // 85px available inside the padding. Horizontally the 8px scrollbar
        // gutter comes off first, leaving 77 for 7 columns of 10 = 70, so 7
        // surplus splits 3 left. Vertically 4 rows of 20 = 80 of 85, so 5
        // surplus splits 2 above. The box is whole cells: no strip is left
        // for the pane backdrop to show through.
        assert_eq!(geom.pane_content_px(rect), (35, 34, 70, 80));
        assert_eq!(geom.content_cells(rect), (7, 4));
        assert_eq!((geom.min_cols(), geom.min_rows()), (5, 2));

        let with_strip = HostGeom {
            top_chrome_px: 16,
            ..geom
        };
        let (_, y, _, _) = with_strip.pane_slot_px(rect);
        assert_eq!(y, 43);
    }

    #[test]
    fn graphite_header_insets_the_grid_below_the_slot() {
        // Linux paint CI (cell 10×19, header 28): slot (8, 52, 410, 494)
        // and content (8, 85, 410, 456). 466px remain under the title row,
        // 24 rows use 456, and the 10px surplus is split 5 above the grid.
        let geom = HostGeom {
            cell_w: 10,
            cell_h: 19,
            window_pad: 8,
            slack_x: 0,
            slack_y: 44,
            pane_gap: 0,
            rail_gap: 0,
            inner_pad: 0,
            top_chrome_px: 0,
            pane_header_px: 0,
            scrollbar_gutter_px: 0,
            rail_side: RailSide::Off,
            rail_px: 0,
            rail_chip_cols: 0,
            sidebar_px: 0,
            chrome: ChromeGeom {
                graphite: true,
                scale_milli: 1000,
            },
        };
        let rect = CellRect {
            col: 0,
            row: 0,
            cols: 41,
            rows: 26,
        };
        assert_eq!(geom.chrome.pane_header(), 28);
        assert_eq!(geom.pane_slot_px(rect), (8, 52, 410, 494));
        assert_eq!(geom.pane_content_px(rect), (8, 85, 410, 456));
        let (sx, sy, sw, sh) = geom.pane_slot_px(rect);
        let header = geom.chrome.pane_header();
        let avail_h = sh - header;
        let used_h = (avail_h / geom.cell_h) * geom.cell_h;
        let extra_h = avail_h - used_h;
        assert_eq!(
            geom.pane_content_px(rect),
            (sx, sy + header + extra_h / 2, sw, used_h)
        );
    }

    #[test]
    fn scrollbar_gutter_sits_in_padding_when_inner_pad_fits() {
        assert_eq!(scrollbar_gutter_for(0), SCROLLBAR_GUTTER_PX);
        assert_eq!(scrollbar_gutter_for(7), SCROLLBAR_GUTTER_PX);
        assert_eq!(scrollbar_gutter_for(8), 0);
        assert_eq!(scrollbar_gutter_for(12), 0);
    }

    #[test]
    fn content_cells_leave_room_for_the_scrollbar_across_a_cell_boundary() {
        // Slot width is `cols * cell_w - pane_gap`. Leftover that used to sit
        // under the bar is `(slot_w - 2*inner_pad) % cell_w`. Sweep both.
        let cell_w = 10usize;
        let cols = 12usize;
        for inner_pad in 0..cell_w {
            for pane_gap in 0..cell_w {
                let geom = HostGeom {
                    cell_w,
                    cell_h: 20,
                    window_pad: 0,
                    slack_x: 0,
                    slack_y: 0,
                    pane_gap,
                    rail_gap: pane_gap,
                    inner_pad,
                    top_chrome_px: 0,
                    pane_header_px: 0,
                    scrollbar_gutter_px: scrollbar_gutter_for(inner_pad),
                    rail_side: RailSide::Off,
                    rail_px: 0,
                    rail_chip_cols: 0,
                    sidebar_px: 0,
                    chrome: ChromeGeom::CLASSIC,
                };
                let rect = CellRect {
                    col: 0,
                    row: 0,
                    cols,
                    rows: 8,
                };
                let (_, _, content_w, _) = geom.pane_content_px(rect);
                let leftover = content_w % cell_w;
                assert!(
                    geom.cells_fit_left_of_gutter(rect),
                    "pad={inner_pad} gap={pane_gap} leftover={leftover} last cell must sit left of the bar"
                );
                let (cx, _, _, _) = geom.pane_content_px(rect);
                let (n_cols, _) = geom.content_cells(rect);
                let (bar_x, _, _, _) = geom.scrollbar_px(rect);
                let last_cell_right = cx + n_cols * cell_w;
                assert!(
                    last_cell_right <= bar_x,
                    "pad={inner_pad} gap={pane_gap} leftover={leftover} cell_right={last_cell_right} bar_x={bar_x}"
                );
            }
        }
    }

    fn slot_gap(runtime: &MuxRuntime) -> (usize, usize, usize) {
        let mut slots: Vec<_> = runtime
            .rects()
            .map(|(_, rect)| {
                let (x, y, w, _) = runtime.geom().pane_slot_px(rect);
                (x, y, w)
            })
            .collect();
        slots.sort_by_key(|slot| slot.0);
        assert_eq!(slots.len(), 2);
        (slots[0].0 + slots[0].2, slots[1].0, slots[0].1)
    }

    #[test]
    fn panes_first_then_new_tab_then_select_restores_gap() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        let base = HostGeom {
            cell_w: 8,
            cell_h: 16,
            window_pad: 5,
            slack_x: 0,
            slack_y: 0,
            pane_gap: 5,
            rail_gap: 5,
            inner_pad: 5,
            top_chrome_px: 0,
            pane_header_px: 0,
            scrollbar_gutter_px: 8,
            rail_side: RailSide::Off,
            rail_px: 0,
            rail_chip_cols: 0,
            sidebar_px: 0,
            chrome: ChromeGeom::CLASSIC,
        };
        runtime.set_geom(base).unwrap();
        assert_eq!(runtime.active_pane_count(), 2);

        runtime.new_tab("/bin/sh", &[]).unwrap();
        let after_new = HostGeom {
            pane_gap: if runtime.active_pane_count() > 1 {
                5
            } else {
                0
            },
            top_chrome_px: 16,
            ..base
        };
        runtime.set_geom(after_new).unwrap();
        assert_eq!(runtime.active_pane_count(), 1);
        assert_eq!(runtime.geom().pane_gap, 0);
        assert_eq!(runtime.tab_count(), 2);

        assert!(runtime.select_tab(0).unwrap());
        assert_eq!(
            runtime.active_pane_count(),
            2,
            "domain leaf count of the split tab, not the 1-pane tab we left"
        );
        let after_back = HostGeom {
            pane_gap: if runtime.active_pane_count() > 1 {
                5
            } else {
                0
            },
            top_chrome_px: 16,
            ..base
        };
        runtime.set_geom(after_back).unwrap();
        assert_eq!(runtime.geom().pane_gap, 5);
        assert_eq!(runtime.geom().window_pad, 5);
        assert_eq!(runtime.geom().top_chrome_px, 16);
        let (left_end, right_start, y) = slot_gap(&runtime);
        assert!(
            right_start >= left_end + 5,
            "gap after panes-first then tab: left_end={left_end} right_start={right_start}"
        );
        assert_eq!(y, 5 + 16 + 2, "window_pad + top_chrome + gap/2");
    }

    #[test]
    fn tabs_first_then_split_keeps_gap() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        runtime.new_tab("/bin/sh", &[]).unwrap();
        let chrome = HostGeom {
            cell_w: 8,
            cell_h: 16,
            window_pad: 5,
            slack_x: 0,
            slack_y: 0,
            pane_gap: if runtime.active_pane_count() > 1 {
                5
            } else {
                0
            },
            rail_gap: 5,
            inner_pad: 5,
            top_chrome_px: 16,
            pane_header_px: 0,
            scrollbar_gutter_px: 8,
            rail_side: RailSide::Off,
            rail_px: 0,
            rail_chip_cols: 0,
            sidebar_px: 0,
            chrome: ChromeGeom::CLASSIC,
        };
        runtime.set_geom(chrome).unwrap();
        assert_eq!(runtime.geom().pane_gap, 0);
        runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        let after_split = HostGeom {
            pane_gap: if runtime.active_pane_count() > 1 {
                5
            } else {
                0
            },
            ..chrome
        };
        runtime.set_geom(after_split).unwrap();
        assert_eq!(runtime.active_pane_count(), 2);
        assert_eq!(runtime.geom().pane_gap, 5);
        let (left_end, right_start, y) = slot_gap(&runtime);
        assert!(
            right_start >= left_end + 5,
            "gap after tabs-first then split: left_end={left_end} right_start={right_start}"
        );
        assert_eq!(y, 5 + 16 + 2);
    }

    #[test]
    fn configured_geometry_resizes_every_live_pty_to_its_content_box() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let first = runtime.focused_id();
        let second = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        let geom = HostGeom {
            cell_w: 10,
            cell_h: 20,
            window_pad: 5,
            slack_x: 0,
            slack_y: 0,
            pane_gap: 5,
            rail_gap: 5,
            inner_pad: 5,
            top_chrome_px: 0,
            pane_header_px: 0,
            scrollbar_gutter_px: 8,
            rail_side: RailSide::Off,
            rail_px: 0,
            rail_chip_cols: 0,
            sidebar_px: 0,
            chrome: ChromeGeom::CLASSIC,
        };

        runtime.resize_with_geom(80, 24, geom).unwrap();

        assert_eq!(
            (runtime.panes[&first].cols, runtime.panes[&first].rows),
            (37, 23)
        );
        assert_eq!(
            (runtime.panes[&second].cols, runtime.panes[&second].rows),
            (37, 23)
        );
        assert_eq!(runtime.panes[&first].emulator.screen().columns(), 37);
        assert_eq!(runtime.panes[&second].emulator.screen().rows(), 23);
    }

    #[test]
    fn phase2a_live_multi_pty_wrong_pane_input_isolation() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let first = runtime.focused_id();
        let second = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        assert_ne!(first, second);
        assert_eq!(runtime.panes.len(), 2);
        assert_eq!(runtime.panes[&first].emulator.screen().columns(), 40);
        assert_eq!(runtime.panes[&second].emulator.screen().columns(), 40);

        runtime.focus(first);
        runtime
            .focused()
            .send_bytes(b"printf 'FIRST_ONLY\\n'\n".to_vec())
            .unwrap();
        drain_until(&mut runtime, "FIRST_ONLY");
        assert!(visible_text(&runtime.panes[&first]).contains("FIRST_ONLY"));
        assert!(!visible_text(&runtime.panes[&second]).contains("FIRST_ONLY"));

        runtime.focus(second);
        runtime
            .focused()
            .send_bytes(b"printf 'SECOND_ONLY\\n'\n".to_vec())
            .unwrap();
        drain_until(&mut runtime, "SECOND_ONLY");
        assert!(visible_text(&runtime.panes[&second]).contains("SECOND_ONLY"));
        assert!(!visible_text(&runtime.panes[&first]).contains("SECOND_ONLY"));

        let third = runtime
            .split_focused("/bin/sh", &[], Axis::Vertical, 0.5)
            .unwrap();
        runtime
            .focused()
            .send_bytes(b"printf 'THIRD_ONLY\n'\n".to_vec())
            .unwrap();
        drain_until(&mut runtime, "THIRD_ONLY");
        assert!(visible_text(&runtime.panes[&third]).contains("THIRD_ONLY"));
        assert!(!visible_text(&runtime.panes[&first]).contains("THIRD_ONLY"));
        assert!(!visible_text(&runtime.panes[&second]).contains("THIRD_ONLY"));
        assert_eq!(runtime.panes.len(), 3);

        let total_area: usize = runtime
            .rects
            .iter()
            .map(|(_, rect)| rect.cols * rect.rows)
            .sum();
        assert_eq!(total_area, 80 * 24);
        for (index, (_, first_rect)) in runtime.rects.iter().enumerate() {
            for (_, second_rect) in runtime.rects.iter().skip(index + 1) {
                let separated = first_rect.col + first_rect.cols <= second_rect.col
                    || second_rect.col + second_rect.cols <= first_rect.col
                    || first_rect.row + first_rect.rows <= second_rect.row
                    || second_rect.row + second_rect.rows <= first_rect.row;
                assert!(separated, "pane rectangles overlap");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn phase2a_resize_applies_distinct_geometry_to_every_pty_and_emulator() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let first = runtime.focused_id();
        let second = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.25)
            .unwrap();
        runtime.resize(100, 30).unwrap();

        assert_eq!(
            (runtime.panes[&first].cols, runtime.panes[&first].rows),
            (25, 30)
        );
        assert_eq!(
            (runtime.panes[&second].cols, runtime.panes[&second].rows),
            (75, 30)
        );
        assert_eq!(runtime.panes[&first].emulator.screen().columns(), 25);
        assert_eq!(runtime.panes[&second].emulator.screen().columns(), 75);

        runtime.focus(first);
        runtime
            .focused()
            .send_bytes(b"stty size; printf 'FIRST_SIZE\\n'\n".to_vec())
            .unwrap();
        runtime.focus(second);
        runtime
            .focused()
            .send_bytes(b"stty size; printf 'SECOND_SIZE\\n'\n".to_vec())
            .unwrap();
        // Wait for the real `stty size` output in each pane, not the echoed
        // command line (which repeats FIRST_SIZE/SECOND_SIZE before stty runs).
        drain_pane_until(&mut runtime, first, "30 25");
        drain_pane_until(&mut runtime, second, "30 75");
    }

    #[test]
    fn hit_testing_returns_pane_local_cells() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let first = runtime.focused_id();
        let second = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        assert_eq!(runtime.pane_at_cell(3, 4), Some((first, 4, 3)));
        assert_eq!(runtime.pane_at_cell(43, 4), Some((second, 4, 3)));
        assert_eq!(runtime.pane_at_cell(80, 4), None);
    }

    #[test]
    fn failed_child_spawn_rolls_back_split_topology_and_focus() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let prior_focus = runtime.focused_id();
        let prior_rects = runtime.rects.clone();

        let error = runtime
            .split_focused(
                "/definitely/not/a/prism-test-program",
                &[],
                Axis::Horizontal,
                0.5,
            )
            .unwrap_err();

        assert!(error.to_string().contains("spawn"));
        assert_eq!(runtime.focused_id(), prior_focus);
        assert_eq!(runtime.rects, prior_rects);
        assert_eq!(runtime.panes.len(), 1);
        assert_eq!(
            runtime
                .domain
                .window(runtime.active_window_id())
                .unwrap()
                .layout
                .panes(),
            &[prior_focus]
        );
    }

    #[test]
    fn attach_exit_with_failure_becomes_placeholder_and_does_not_collapse() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let first = runtime.focused_id();
        let second = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        runtime.mark_attach_session(second, "2".into(), "seat".into());
        assert!(runtime.toggle_zoom().unwrap());
        runtime.panes.get_mut(&second).unwrap().log_exit_reason = Some("exited 1".into());
        runtime.panes.get_mut(&second).unwrap().child_alive = false;
        assert!(runtime.drain_all().0);
        assert!(runtime.is_placeholder(second));
        assert_eq!(runtime.zoomed_pane(), None);
        assert_eq!(runtime.panes.len(), 2);
        assert_eq!(runtime.active_pane_count(), 2);
        assert!(!runtime.all_children_exited());
        let text = visible_text(&runtime.panes[&second]);
        assert!(text.contains("seat"), "{text:?}");
        assert!(text.contains("Enter to reopen"), "{text:?}");
        assert!(runtime.panes.contains_key(&first));
    }

    #[cfg(unix)]
    #[test]
    fn clean_attach_pty_exit_preserves_success_status() {
        let mut runtime =
            MuxRuntime::spawn_with_wake("/bin/sh", &[], 80, 24, Arc::new(|| {})).unwrap();
        let pane = runtime.focused_id();
        runtime.mark_attach_session(pane, "2".into(), "seat".into());
        runtime.focused().send_bytes(b"exit 0\n".to_vec()).unwrap();

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut events = Vec::new();
        while Instant::now() < deadline {
            let _ = runtime.drain_all();
            events = runtime.take_exited_attach_sessions();
            if !events.is_empty() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(events, vec![(pane, "2".to_string(), "seat".to_string())]);
        assert!(runtime.all_children_exited());
    }

    #[test]
    fn clean_attach_exit_closes_pane_and_reports_session() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let first = runtime.focused_id();
        let second = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        runtime.mark_attach_session(second, "2".into(), "seat".into());
        runtime.panes.get_mut(&second).unwrap().log_exit_reason = Some("exited 0".into());
        runtime.panes.get_mut(&second).unwrap().child_alive = false;

        assert!(runtime.drain_all().0);
        assert!(!runtime.panes.contains_key(&second));
        assert!(runtime.panes.contains_key(&first));
        assert!(!runtime.is_placeholder(first));
        assert_eq!(
            runtime.take_exited_attach_sessions(),
            vec![(second, "2".to_string(), "seat".to_string())]
        );
    }

    #[test]
    fn clean_attach_exit_on_last_pane_signals_host_teardown() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let pane = runtime.focused_id();
        runtime.mark_attach_session(pane, "2".into(), "seat".into());
        runtime.panes.get_mut(&pane).unwrap().log_exit_reason = Some("exited 0".into());
        runtime.panes.get_mut(&pane).unwrap().child_alive = false;

        let _ = runtime.drain_all();
        assert!(runtime.all_children_exited());
        assert_eq!(
            runtime.take_exited_attach_sessions(),
            vec![(pane, "2".to_string(), "seat".to_string())]
        );
    }

    #[test]
    fn placeholder_close_intermediate_last_tab_and_last_slot() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let first = runtime.focused_id();
        runtime.mark_attach_session(first, "1".into(), "a".into());
        let second = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        runtime.mark_attach_session(second, "2".into(), "b".into());
        runtime.panes.get_mut(&second).unwrap().child_alive = false;
        assert!(runtime.drain_all().0);
        runtime.focus(second);
        assert!(runtime.close_focused().unwrap());
        assert_eq!(runtime.panes.len(), 1);
        assert!(runtime.panes.contains_key(&first));

        runtime.new_tab("/bin/sh", &[]).unwrap();
        let extra_pane = runtime.focused_id();
        runtime.mark_attach_session(extra_pane, "3".into(), "c".into());
        runtime.panes.get_mut(&extra_pane).unwrap().child_alive = false;
        assert!(runtime.drain_all().0);
        assert!(runtime.is_placeholder(extra_pane));
        assert!(runtime.close_focused().unwrap());
        assert_eq!(runtime.tab_count(), 1);

        runtime.panes.get_mut(&first).unwrap().child_alive = false;
        assert!(runtime.drain_all().0);
        assert!(runtime.is_placeholder(first));
        assert!(!runtime.all_children_exited());
        runtime.focus(first);
        assert!(runtime.close_focused().unwrap());
        assert!(runtime.all_children_exited());
    }

    #[cfg(unix)]
    #[test]
    fn exited_local_child_stops_input_reporting_and_keeps_output() {
        let mut runtime = MuxRuntime::spawn(
            "/bin/sh",
            &[
                "-c".into(),
                r"printf '\033[?1000;1002;1003;1006;1004;2004;7700hEXIT_MARKER'".into(),
            ],
            80,
            24,
        )
        .unwrap();
        let pane = runtime.focused_id();
        // The exit can be marked before the last output chunk is applied, so wait for both the
        // marker on screen and the exit, not for the exit alone.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let child = runtime.panes.get_mut(&pane).unwrap();
            child.drain();
            let mut row = String::new();
            for cell in child.emulator.screen().view_row(0).unwrap() {
                cell.write_grapheme_into(&mut row);
            }
            if (!child.child_alive && row.starts_with("EXIT_MARKER")) || Instant::now() >= deadline
            {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!runtime.panes[&pane].child_alive, "child did not exit");
        let output_deadline = Instant::now() + Duration::from_secs(1);
        let mut text = String::new();
        loop {
            text.clear();
            for cell in runtime.panes[&pane].emulator.screen().view_row(0).unwrap() {
                cell.write_grapheme_into(&mut text);
            }
            if text.starts_with("EXIT_MARKER") || Instant::now() >= output_deadline {
                break;
            }
            runtime.panes.get_mut(&pane).unwrap().drain();
            thread::sleep(Duration::from_millis(5));
        }
        let child = &runtime.panes[&pane];
        assert!(
            text.starts_with("EXIT_MARKER"),
            "final PTY output: {text:?}"
        );
        assert_eq!(
            child.emulator.mouse_tracking(),
            prismattyc_emulator::MouseTracking::Off
        );
        assert!(!child.emulator.mouse_sgr());
        assert!(!child.emulator.mouse_wheel_only());
        assert!(!child.emulator.focus_report());
        assert!(!child.emulator.bracketed_paste());
    }

    #[test]
    fn placeholder_reopen_respawns_child() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let pane = runtime.focused_id();
        runtime.mark_attach_session(pane, "9".into(), "work".into());
        let child = runtime.panes.get_mut(&pane).unwrap();
        let _ = child
            .emulator
            .feed(b"old app\x1b[?1003;1006;1004;2004;7700h");
        child.child_alive = false;
        assert!(runtime.drain_all().0);
        assert!(runtime.is_placeholder(pane));
        assert!(runtime.respawn_attach(pane, "/bin/sh", &[]).unwrap());
        assert!(!runtime.is_placeholder(pane));
        assert!(runtime.panes[&pane].child_alive);
        assert_eq!(runtime.attach_session_of(pane), Some("9"));
        let emulator = &runtime.panes[&pane].emulator;
        assert_eq!(
            emulator.mouse_tracking(),
            prismattyc_emulator::MouseTracking::Off
        );
        assert!(!emulator.mouse_sgr());
        assert!(!emulator.mouse_wheel_only());
        assert!(!emulator.focus_report());
        assert!(!emulator.bracketed_paste());
    }

    #[test]
    fn placeholder_gone_keeps_slot_and_names_the_session() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let pane = runtime.focused_id();
        runtime.mark_attach_session(pane, "4".into(), "mail".into());
        runtime.panes.get_mut(&pane).unwrap().child_alive = false;
        assert!(runtime.drain_all().0);
        runtime.placeholder_gone(pane, "mail");
        assert!(runtime.is_placeholder(pane));
        assert!(!runtime.all_children_exited());
        let text = visible_text(&runtime.panes[&pane]);
        assert!(text.contains("session mail is gone"), "{text:?}");
        assert!(text.contains("Enter to reopen"), "{text:?}");
    }

    #[test]
    fn exited_nonfinal_pane_collapses_layout_and_resizes_survivor() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let first = runtime.focused_id();
        let second = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        runtime.panes.get_mut(&second).unwrap().child_alive = false;

        assert!(runtime.drain_all().0);
        assert_eq!(runtime.focused_id(), first);
        assert_eq!(runtime.panes.len(), 1);
        assert_eq!(
            (runtime.panes[&first].cols, runtime.panes[&first].rows),
            (80, 24)
        );
        assert_eq!(runtime.rects.len(), 1);
        assert_eq!(runtime.rects[0].0, first);
        assert_eq!(runtime.rects[0].1.cols, 80);
    }

    #[test]
    fn ensure_even_columns_three_makes_even_widths() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 90, 24).unwrap();
        assert!(runtime.ensure_even_columns("/bin/sh", &[], 3).unwrap());
        assert_eq!(runtime.active_pane_count(), 3);
        let widths: Vec<usize> = runtime.rects().map(|(_, r)| r.cols).collect();
        assert_eq!(widths.len(), 3);
        assert_eq!(widths.iter().sum::<usize>(), 90);
        let min = *widths.iter().min().unwrap();
        let max = *widths.iter().max().unwrap();
        assert!(max - min <= 1, "uneven {widths:?}");
    }

    #[test]
    fn ensure_even_columns_two_is_fifty_fifty() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        assert!(runtime.ensure_even_columns("/bin/sh", &[], 2).unwrap());
        assert_eq!(runtime.active_pane_count(), 2);
        let widths: Vec<usize> = runtime.rects().map(|(_, r)| r.cols).collect();
        assert_eq!(widths.iter().sum::<usize>(), 80);
        let min = *widths.iter().min().unwrap();
        let max = *widths.iter().max().unwrap();
        assert!(max - min <= 1, "uneven {widths:?}");
    }

    fn spawn_n_panes(n: usize, cols: usize, rows: usize) -> MuxRuntime {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], cols, rows).unwrap();
        for _ in 1..n {
            runtime
                .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
                .unwrap();
        }
        runtime
    }

    fn layout_shape(layout: &PaneLayout) -> String {
        match layout {
            PaneLayout::Leaf(_) => "L".into(),
            PaneLayout::Split(split) => {
                let axis = match split.axis {
                    Axis::Horizontal => "H",
                    Axis::Vertical => "V",
                };
                format!(
                    "[{axis} {} {}]",
                    layout_shape(&split.first),
                    layout_shape(&split.second)
                )
            }
        }
    }

    #[test]
    fn layout_presets_tree_shape_one_to_four_panes() {
        for n in 1..=4usize {
            let mut runtime = spawn_n_panes(n, 80, 24);
            let ids = runtime.active_layout().panes();
            assert_eq!(ids.len(), n);

            if n == 1 {
                assert_eq!(
                    runtime.apply_preset(LayoutPreset::Single).unwrap(),
                    PresetOutcome::Applied
                );
                assert_eq!(layout_shape(&runtime.active_layout()), "L");
            } else {
                let prior = runtime.active_layout();
                assert_eq!(
                    runtime.apply_preset(LayoutPreset::Single).unwrap(),
                    PresetOutcome::Unchanged("preset single needs one pane")
                );
                assert_eq!(runtime.active_layout(), prior);
                assert_eq!(runtime.active_pane_count(), n);
            }

            let expected_h = match n {
                1 => "L",
                2 => "[H L L]",
                3 => "[H L [H L L]]",
                4 => "[H L [H L [H L L]]]",
                _ => unreachable!(),
            };
            let expected_v = expected_h.replace('H', "V");
            let expected_grid = match n {
                1 => "L",
                2 => "[V L L]",
                3 => "[V [H L L] L]",
                4 => "[V [H L L] [H L L]]",
                _ => unreachable!(),
            };

            assert_eq!(
                runtime.apply_preset(LayoutPreset::SplitH).unwrap(),
                PresetOutcome::Applied
            );
            assert_eq!(runtime.active_pane_count(), n, "split-h must not spawn");
            assert_eq!(layout_shape(&runtime.active_layout()), expected_h);
            assert_eq!(runtime.active_layout().panes(), ids);

            assert_eq!(
                runtime.apply_preset(LayoutPreset::SplitV).unwrap(),
                PresetOutcome::Applied
            );
            assert_eq!(runtime.active_pane_count(), n, "split-v must not spawn");
            assert_eq!(layout_shape(&runtime.active_layout()), expected_v);
            assert_eq!(runtime.active_layout().panes(), ids);

            assert_eq!(
                runtime.apply_preset(LayoutPreset::Grid).unwrap(),
                PresetOutcome::Applied
            );
            assert_eq!(runtime.active_pane_count(), n, "grid must not spawn");
            assert_eq!(layout_shape(&runtime.active_layout()), expected_grid);
            assert_eq!(runtime.active_layout().panes(), ids);
        }
    }

    #[test]
    fn layout_preset_single_leaves_zoom_when_noop() {
        let mut runtime = spawn_n_panes(2, 80, 24);
        assert!(runtime.toggle_zoom().unwrap());
        let zoomed = runtime.zoomed_pane();
        let prior = runtime.active_layout();
        assert_eq!(
            runtime.apply_preset(LayoutPreset::Single).unwrap(),
            PresetOutcome::Unchanged("preset single needs one pane")
        );
        assert_eq!(runtime.zoomed_pane(), zoomed);
        assert_eq!(runtime.active_layout(), prior);
    }

    #[test]
    fn arrange_grow_spawns_shells_and_keeps_focus() {
        let mut runtime = spawn_n_panes(1, 80, 24);
        let first = runtime.focused_id();
        assert_eq!(
            runtime
                .arrange(ArrangeTarget::Grid, "/bin/sh", &[])
                .unwrap(),
            ArrangeOutcome::Applied { spawned: 3 }
        );
        assert_eq!(runtime.active_pane_count(), 4);
        assert_eq!(runtime.focused_id(), first, "growing keeps focus");
        assert!(!runtime.is_zoomed());

        let mut runtime = spawn_n_panes(1, 80, 24);
        assert_eq!(
            runtime
                .arrange(ArrangeTarget::Split, "/bin/sh", &[])
                .unwrap(),
            ArrangeOutcome::Applied { spawned: 1 }
        );
        assert_eq!(runtime.active_pane_count(), 2);
        assert_eq!(layout_shape(&runtime.active_layout()), "[H L L]");
    }

    #[test]
    fn tab_pane_mail_aligns_with_tab_infos() {
        let runtime = spawn_n_panes(2, 80, 24);
        let infos = runtime.tab_infos();
        let mail = runtime.tab_pane_mail();
        assert_eq!(mail.len(), infos.len());
        for (info, panes) in infos.iter().zip(mail.iter()) {
            let n = if info.handles == 0 { 1 } else { info.handles };
            assert_eq!(panes.len(), n);
            assert!(panes.iter().all(|&depth| depth == 0));
        }
    }

    #[test]
    fn tab_pane_attention_aligns_with_tab_infos() {
        let runtime = spawn_n_panes(2, 80, 24);
        let infos = runtime.tab_infos();
        let attention = runtime.tab_pane_attention();
        assert_eq!(attention.len(), infos.len());
        for (info, panes) in infos.iter().zip(attention.iter()) {
            let n = if info.handles == 0 { 1 } else { info.handles };
            assert_eq!(panes.len(), n);
            assert!(panes.iter().all(|flag| !*flag));
        }
    }

    #[cfg(unix)]
    #[test]
    fn focus_next_attention_pane_cycles_layout_order() {
        let mut runtime = MuxRuntime::spawn("/bin/cat", &[], 80, 24).unwrap();
        let first = runtime.focused_id();
        let second = runtime
            .split_focused("/bin/cat", &[], Axis::Horizontal, 0.5)
            .unwrap();
        runtime.focus(first);
        for pane in [second, first] {
            runtime.panes.get_mut(&pane).unwrap().attention = Some("needs input".to_string());
        }
        assert!(runtime.focus_next_attention_pane());
        assert_eq!(runtime.focused_id(), second);
        assert!(runtime.panes[&second].attention.is_none());
        assert!(runtime.focus_next_attention_pane());
        assert_eq!(runtime.focused_id(), first);
        assert!(runtime.panes[&first].attention.is_none());
        assert!(!runtime.focus_next_attention_pane());
    }

    #[test]
    fn current_arrange_follows_the_active_tab_shape() {
        let mut runtime = spawn_n_panes(1, 80, 24);
        assert_eq!(runtime.current_arrange(), Some(ArrangeTarget::Single));
        runtime
            .arrange(ArrangeTarget::Split, "/bin/sh", &[])
            .unwrap();
        assert_eq!(runtime.current_arrange(), Some(ArrangeTarget::Split));
        runtime
            .arrange(ArrangeTarget::Grid, "/bin/sh", &[])
            .unwrap();
        assert_eq!(runtime.current_arrange(), Some(ArrangeTarget::Grid));
        runtime
            .arrange(ArrangeTarget::Single, "/bin/sh", &[])
            .unwrap();
        assert_eq!(
            runtime.current_arrange(),
            Some(ArrangeTarget::Single),
            "a zoomed grid shows one pane"
        );
        // Three side-by-side panes match no button.
        let runtime = spawn_n_panes(3, 120, 24);
        assert_eq!(runtime.current_arrange(), None);
    }

    #[test]
    fn arrange_shape_ignores_ratios_and_rejects_other_trees() {
        let ids = spawn_n_panes(4, 160, 24).active_pane_ids();
        let leaf = |index: usize| PaneLayout::leaf(ids[index]);
        let split = |axis, ratio, first, second| {
            PaneLayout::Split(prismattyc_mux::Split {
                axis,
                ratio,
                first: Box::new(first),
                second: Box::new(second),
            })
        };
        let dragged = split(Axis::Horizontal, 0.3, leaf(0), leaf(1));
        assert_eq!(arrange_shape(&dragged), Some(ArrangeTarget::Split));
        let stacked = split(Axis::Vertical, 0.5, leaf(0), leaf(1));
        assert_eq!(arrange_shape(&stacked), None, "top/bottom is not Split");
        let grid = split(
            Axis::Vertical,
            0.6,
            split(Axis::Horizontal, 0.5, leaf(0), leaf(1)),
            split(Axis::Horizontal, 0.4, leaf(2), leaf(3)),
        );
        assert_eq!(arrange_shape(&grid), Some(ArrangeTarget::Grid));
        let ragged = split(
            Axis::Vertical,
            0.5,
            split(Axis::Horizontal, 0.5, leaf(0), leaf(1)),
            leaf(2),
        );
        assert_eq!(arrange_shape(&ragged), None);
    }

    #[test]
    fn arrange_shrink_zooms_without_closing() {
        let mut runtime = spawn_n_panes(1, 80, 24);
        runtime
            .arrange(ArrangeTarget::Grid, "/bin/sh", &[])
            .unwrap();
        assert_eq!(runtime.active_pane_count(), 4);
        let focused = runtime.focused_id();
        assert_eq!(
            runtime
                .arrange(ArrangeTarget::Single, "/bin/sh", &[])
                .unwrap(),
            ArrangeOutcome::Zoomed {
                total: 4,
                hidden: 3
            }
        );
        assert_eq!(runtime.active_pane_count(), 4, "shrinking never closes");
        assert_eq!(runtime.zoomed_pane(), Some(focused));
        assert_eq!(
            runtime
                .arrange(ArrangeTarget::Single, "/bin/sh", &[])
                .unwrap(),
            ArrangeOutcome::Unchanged,
            "repeating the shrink is a no-op"
        );

        let mut runtime = spawn_n_panes(1, 80, 24);
        runtime
            .arrange(ArrangeTarget::Grid, "/bin/sh", &[])
            .unwrap();
        assert_eq!(
            runtime
                .arrange(ArrangeTarget::Split, "/bin/sh", &[])
                .unwrap(),
            ArrangeOutcome::Zoomed {
                total: 4,
                hidden: 3
            }
        );
        assert_eq!(runtime.active_pane_count(), 4);
        assert_eq!(
            runtime
                .arrange(ArrangeTarget::Grid, "/bin/sh", &[])
                .unwrap(),
            ArrangeOutcome::Applied { spawned: 0 },
            "regrowing retile-unzooms"
        );
        assert!(!runtime.is_zoomed());
    }

    #[test]
    fn layout_preset_unzooms_before_retile() {
        let mut runtime = spawn_n_panes(2, 80, 24);
        assert!(runtime.toggle_zoom().unwrap());
        assert_eq!(
            runtime.apply_preset(LayoutPreset::SplitH).unwrap(),
            PresetOutcome::Applied
        );
        assert_eq!(runtime.zoomed_pane(), None);
        assert_eq!(layout_shape(&runtime.active_layout()), "[H L L]");
    }

    #[test]
    fn layout_preset_minima_fail_leaves_layout_unchanged() {
        let mut runtime = spawn_n_panes(1, 80, 24);
        assert!(runtime.ensure_even_quadrants("/bin/sh", &[]).unwrap());
        assert_eq!(runtime.active_pane_count(), 4);
        runtime.resize(6, 24).unwrap();
        let prior = runtime.active_layout();
        let err = runtime
            .apply_preset(LayoutPreset::SplitH)
            .expect_err("4 even columns need 8 cols");
        assert!(
            err.to_string()
                .contains("layout cannot satisfy minimum pane geometry"),
            "{err}"
        );
        assert_eq!(runtime.active_layout(), prior);
        assert_eq!(runtime.active_pane_count(), 4);
    }

    #[test]
    fn ensure_even_quadrants_four_is_two_by_two() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        assert!(runtime.ensure_even_quadrants("/bin/sh", &[]).unwrap());
        assert_eq!(runtime.active_pane_count(), 4);
        let rects: Vec<_> = runtime.rects().collect();
        assert_eq!(rects.len(), 4);
        let rows: Vec<usize> = rects.iter().map(|(_, r)| r.row).collect();
        let distinct_rows: std::collections::BTreeSet<_> = rows.iter().copied().collect();
        assert_eq!(distinct_rows.len(), 2);
        let cols_sum_top: usize = rects
            .iter()
            .filter(|(_, r)| r.row == *distinct_rows.iter().next().unwrap())
            .map(|(_, r)| r.cols)
            .sum();
        assert_eq!(cols_sum_top, 80);
        let heights: std::collections::BTreeSet<_> = rects.iter().map(|(_, r)| r.rows).collect();
        assert!(heights.len() <= 2);
        let hmin = *heights.iter().min().unwrap();
        let hmax = *heights.iter().max().unwrap();
        assert!(hmax - hmin <= 1, "uneven heights {heights:?}");
    }

    fn full_rect(runtime: &MuxRuntime) -> CellRect {
        CellRect {
            col: 0,
            row: 0,
            cols: runtime.cols(),
            rows: runtime.rows(),
        }
    }

    #[test]
    fn zoom_projects_the_focused_pane_over_the_whole_tab_and_restores() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let left = runtime.focused_id();
        let right = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        let split_rects: Vec<_> = runtime.rects().collect();
        let left_pty = (runtime.panes[&left].cols, runtime.panes[&left].rows);

        assert!(runtime.toggle_zoom().unwrap());
        assert_eq!(runtime.zoomed_pane(), Some(right));
        let zoomed: Vec<_> = runtime.rects().collect();
        assert_eq!(zoomed, vec![(right, full_rect(&runtime))]);
        let (cols, rows) = runtime.geom().content_cells(full_rect(&runtime));
        assert_eq!(
            (runtime.panes[&right].cols, runtime.panes[&right].rows),
            (cols, rows)
        );
        assert_eq!(
            (runtime.panes[&left].cols, runtime.panes[&left].rows),
            left_pty,
            "hidden sibling keeps its PTY size"
        );
        assert_eq!(runtime.active_pane_count(), 2, "topology is untouched");
        assert!(runtime.tab_infos()[0].zoomed);

        assert!(runtime.toggle_zoom().unwrap());
        assert_eq!(runtime.zoomed_pane(), None);
        assert_eq!(runtime.rects().collect::<Vec<_>>(), split_rects);
        assert!(!runtime.tab_infos()[0].zoomed);
    }

    #[test]
    fn float_lifts_one_pane_over_the_reflowed_sibling_and_dock_restores_the_tile() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let left = runtime.focused_id();
        let gone = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        let overlay = CellRect {
            col: 10,
            row: 4,
            cols: 30,
            rows: 8,
        };
        assert!(runtime.close_focused().unwrap());
        assert!(
            !runtime.float_pane(gone, overlay).unwrap(),
            "a pane that has left the tile cannot float"
        );
        let right = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        let tiled = runtime.rects().collect::<Vec<_>>();
        assert_eq!(runtime.dividers().len(), 1);

        assert!(runtime.float_pane(right, overlay).unwrap());
        assert_eq!(runtime.zoomed_pane(), None);
        assert_eq!(runtime.active_pane_count(), 2, "the tree stays tiled");
        let floated = runtime.rects().collect::<Vec<_>>();
        assert_eq!(floated, vec![(left, full_rect(&runtime)), (right, overlay)]);
        assert!(runtime.dividers().is_empty());
        let (cols, rows) = runtime.geom().content_cells(overlay);
        assert_eq!(
            (runtime.panes[&right].cols, runtime.panes[&right].rows),
            (cols, rows)
        );
        runtime.resize(90, 28).unwrap();
        assert_eq!(
            runtime.rects().collect::<Vec<_>>(),
            vec![(left, full_rect(&runtime)), (right, overlay)],
            "a resize keeps the overlay and reflows the sibling"
        );
        runtime.resize(80, 24).unwrap();

        let record = runtime.float_record("work").unwrap();
        assert_eq!(record.space, "work");
        assert_eq!(record.session, "default");
        assert_eq!(record.window_slot, 0);
        assert_eq!(record.pane_slot, 1);
        assert_eq!(
            (record.col, record.row, record.cols, record.rows),
            (10, 4, 30, 8)
        );

        assert!(runtime.dock_float().unwrap());
        assert!(!runtime.dock_float().unwrap());
        assert!(runtime.float_record("work").is_none());
        assert_eq!(runtime.rects().collect::<Vec<_>>(), tiled);
        assert_eq!(runtime.dividers().len(), 1);

        let mut other = record.clone();
        other.session = "elsewhere".to_string();
        assert!(!runtime.restore_float(&other).unwrap());
        assert_eq!(runtime.rects().collect::<Vec<_>>(), tiled);
        assert!(runtime.restore_float(&record).unwrap());
        assert_eq!(runtime.rects().collect::<Vec<_>>(), floated);

        assert!(runtime.focus(left));
        assert!(runtime.toggle_zoom().unwrap());
        assert_eq!(runtime.zoomed_pane(), Some(left));
        assert!(runtime.float_record("work").is_none());
        assert_eq!(
            runtime.rects().collect::<Vec<_>>(),
            vec![(left, full_rect(&runtime))]
        );
        assert!(runtime.float_pane(right, overlay).unwrap());
        assert_eq!(runtime.zoomed_pane(), None);
        assert_eq!(runtime.rects().collect::<Vec<_>>(), floated);
    }

    #[test]
    fn move_float_repositions_the_overlay_and_keeps_the_tile() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        assert!(!runtime.move_float(20, 6).unwrap());
        let left = runtime.focused_id();
        let right = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        let tiled = runtime.rects().collect::<Vec<_>>();
        let overlay = CellRect {
            col: 10,
            row: 4,
            cols: 30,
            rows: 8,
        };
        assert!(runtime.float_pane(right, overlay).unwrap());
        let pty = (runtime.panes[&right].cols, runtime.panes[&right].rows);

        assert!(runtime.move_float(20, 6).unwrap());
        let moved = CellRect {
            col: 20,
            row: 6,
            cols: 30,
            rows: 8,
        };
        assert_eq!(
            runtime.rects().collect::<Vec<_>>(),
            vec![(left, full_rect(&runtime)), (right, moved)]
        );
        assert_eq!(runtime.active_pane_count(), 2);
        assert_eq!(
            (runtime.panes[&right].cols, runtime.panes[&right].rows),
            pty,
            "a move keeps the overlay size"
        );
        let record = runtime.float_record("work").unwrap();
        assert_eq!(
            (record.col, record.row, record.cols, record.rows),
            (20, 6, 30, 8)
        );

        assert!(runtime.move_float(70, 20).unwrap());
        assert_eq!(
            runtime.rects().collect::<Vec<_>>(),
            vec![
                (left, full_rect(&runtime)),
                (
                    right,
                    CellRect {
                        col: 50,
                        row: 16,
                        cols: 30,
                        rows: 8,
                    }
                )
            ],
            "a move past the edge stays inside the window"
        );
        let record = runtime.float_record("work").unwrap();
        assert_eq!((record.col, record.row), (50, 16));
        assert!(runtime.dock_float().unwrap());
        assert_eq!(runtime.rects().collect::<Vec<_>>(), tiled);
    }

    #[test]
    fn float_edges_cover_a_band_inside_and_outside_the_border() {
        let band = FLOAT_RESIZE_BAND;
        assert!(band >= 4, "the resize zone is at least a few pixels");
        let (x, y, w, h) = (100, 80, 200, 120);
        assert_eq!(
            float_border_edge(x + w / 2, y + h / 2, x, y, w, h, band),
            None
        );
        assert_eq!(
            float_border_edge(x + 2, y + h / 2, x, y, w, h, band),
            Some(FloatEdge::Left)
        );
        assert_eq!(
            float_border_edge(x.saturating_sub(3), y + h / 2, x, y, w, h, band),
            Some(FloatEdge::Left),
            "the band reaches outside the border"
        );
        assert_eq!(
            float_border_edge(x.saturating_sub(band + 1), y + h / 2, x, y, w, h, band),
            None
        );
        assert_eq!(
            float_border_edge(x + w - 2, y + h / 2, x, y, w, h, band),
            Some(FloatEdge::Right)
        );
        assert_eq!(
            float_border_edge(x + w / 2, y + 2, x, y, w, h, band),
            Some(FloatEdge::Top)
        );
        assert_eq!(
            float_border_edge(x + w / 2, y + h + 2, x, y, w, h, band),
            Some(FloatEdge::Bottom)
        );
        assert_eq!(
            float_border_edge(x + 2, y + 2, x, y, w, h, band),
            Some(FloatEdge::TopLeft)
        );
        assert_eq!(
            float_border_edge(x + w + 2, y + h - 2, x, y, w, h, band),
            Some(FloatEdge::BottomRight)
        );
    }

    #[test]
    fn resizing_a_float_keeps_the_anchored_edge_and_the_minimum() {
        let bounds = CellRect {
            col: 0,
            row: 0,
            cols: 80,
            rows: 24,
        };
        let origin = CellRect {
            col: 10,
            row: 4,
            cols: 30,
            rows: 8,
        };
        let wider = anchored_float_rect(origin, bounds, 2, 1, FloatEdge::Right, 5, 0);
        assert_eq!(wider.col, 10, "the left edge stays");
        assert_eq!(wider.cols, 35);
        let past = anchored_float_rect(origin, bounds, 2, 1, FloatEdge::Right, 100, 0);
        assert_eq!(past.col, 10);
        assert_eq!(
            past.col + past.cols,
            80,
            "the right edge clamps to the window"
        );
        let narrow = anchored_float_rect(origin, bounds, 2, 1, FloatEdge::Right, -100, 0);
        assert_eq!(narrow.cols, 2, "the pane does not shrink below the minimum");
        assert_eq!(narrow.col, 10);
        let left = anchored_float_rect(origin, bounds, 2, 1, FloatEdge::Left, -4, 0);
        assert_eq!(left.col, 6);
        assert_eq!(left.col + left.cols, origin.col + origin.cols);
        let left_wall = anchored_float_rect(origin, bounds, 2, 1, FloatEdge::Left, -100, 0);
        assert_eq!(left_wall.col, 0);
        assert_eq!(left_wall.col + left_wall.cols, origin.col + origin.cols);
        let corner = anchored_float_rect(origin, bounds, 2, 1, FloatEdge::BottomRight, 2, 3);
        assert_eq!((corner.cols, corner.rows), (32, 11));
        assert_eq!((corner.col, corner.row), (10, 4));
    }

    #[test]
    fn resizing_a_float_updates_the_pty_on_release_and_the_saved_size() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let left = runtime.focused_id();
        let right = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        let overlay = CellRect {
            col: 10,
            row: 4,
            cols: 30,
            rows: 10,
        };
        assert!(runtime.float_pane(right, overlay).unwrap());
        let before = (runtime.panes[&right].cols, runtime.panes[&right].rows);
        let geom = runtime.geom();
        let (sx, sy, sw, sh) = geom.pane_slot_px(overlay);
        let on_right = (sx + sw - 1, sy + sh / 2);
        assert_eq!(
            runtime.float_edge_at(on_right.0, on_right.1),
            Some(FloatEdge::Right)
        );
        assert!(runtime.begin_float_drag(on_right.0, on_right.1));
        let started = Instant::now();
        assert!(runtime
            .update_float_drag_at(on_right.0 + geom.cell_w * 4, on_right.1, started)
            .unwrap());
        let preview = runtime
            .rects()
            .find(|(pane, _)| *pane == right)
            .map(|(_, rect)| rect)
            .unwrap();
        assert!(
            preview.cols > overlay.cols,
            "the frame grows during the drag"
        );
        let mid_pty = (runtime.panes[&right].cols, runtime.panes[&right].rows);
        assert!(runtime
            .update_float_drag_at(
                on_right.0 + geom.cell_w * 6,
                on_right.1,
                started + Duration::from_millis(10),
            )
            .unwrap());
        assert_eq!(
            (runtime.panes[&right].cols, runtime.panes[&right].rows),
            mid_pty,
            "a second nudge inside the throttle does not resize the PTY again"
        );
        assert!(runtime.end_float_drag());
        let visible = runtime
            .rects()
            .find(|(pane, _)| *pane == right)
            .map(|(_, rect)| rect)
            .unwrap();
        let (cols, rows) = geom.content_cells(visible);
        assert_eq!(
            (runtime.panes[&right].cols, runtime.panes[&right].rows),
            (cols, rows),
            "release sizes the PTY to the visible grid"
        );
        assert_ne!(
            (runtime.panes[&right].cols, runtime.panes[&right].rows),
            before
        );
        let record = runtime.float_record("work").unwrap();
        assert_eq!(
            (record.cols as usize, record.rows as usize),
            (visible.cols, visible.rows)
        );
        assert!(runtime.dock_float().unwrap());
        assert!(runtime.restore_float(&record).unwrap());
        let restored = runtime
            .rects()
            .find(|(pane, _)| *pane == right)
            .map(|(_, rect)| rect)
            .unwrap();
        assert_eq!(restored, visible, "relaunch keeps the resized overlay");
        assert_eq!(
            (runtime.panes[&right].cols, runtime.panes[&right].rows),
            (cols, rows)
        );
        runtime.focus(right);
        assert!(runtime.nudge_float(-1, 0).unwrap());
        assert_eq!(runtime.floated_rect().unwrap().1.cols, visible.cols - 1);
        assert!(!runtime.nudge_float(0, 0).unwrap());
        runtime.focus(left);
        assert!(
            !runtime.nudge_float(1, 0).unwrap(),
            "another pane's keys do not resize it"
        );
    }

    #[test]
    fn dragging_the_overlay_moves_it_and_a_press_on_the_tile_does_not() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        assert!(!runtime.begin_float_drag(12, 6));
        assert!(!runtime.update_float_drag(17, 8).unwrap());
        let left = runtime.focused_id();
        let right = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        let tiled = runtime.rects().collect::<Vec<_>>();
        let overlay = CellRect {
            col: 10,
            row: 4,
            cols: 30,
            rows: 8,
        };
        assert!(runtime.float_pane(right, overlay).unwrap());
        runtime.focus(left);
        let pty = (runtime.panes[&right].cols, runtime.panes[&right].rows);

        assert_eq!(runtime.pane_at_px(12, 6), Some(right));
        assert_eq!(runtime.pane_at_px(0, 0), Some(left));
        assert_eq!(runtime.pane_at_cell(12, 6), Some((right, 2, 2)));
        assert!(!runtime.begin_float_drag(0, 0));
        assert!(!runtime.update_float_drag(17, 8).unwrap());
        assert_eq!(
            runtime.rects().collect::<Vec<_>>(),
            vec![(left, full_rect(&runtime)), (right, overlay)]
        );
        assert_eq!(runtime.focused_id(), left);

        assert!(runtime.begin_float_drag(25, 8));
        assert_eq!(runtime.focused_id(), right);
        assert!(runtime.update_float_drag(30, 10).unwrap());
        let moved = CellRect {
            col: 15,
            row: 6,
            cols: 30,
            rows: 8,
        };
        assert_eq!(
            runtime.rects().collect::<Vec<_>>(),
            vec![(left, full_rect(&runtime)), (right, moved)],
            "a drag moves the overlay by whole cells"
        );
        assert!(runtime.update_float_drag(30, 10).unwrap());
        assert_eq!(
            runtime.rects().collect::<Vec<_>>(),
            vec![(left, full_rect(&runtime)), (right, moved)]
        );
        assert!(runtime.update_float_drag(13, 2).unwrap());
        assert_eq!(
            runtime.rects().collect::<Vec<_>>(),
            vec![
                (left, full_rect(&runtime)),
                (
                    right,
                    CellRect {
                        col: 0,
                        row: 0,
                        cols: 30,
                        rows: 8,
                    }
                )
            ]
        );
        assert!(runtime.update_float_drag(200, 40).unwrap());
        let clamped = CellRect {
            col: 50,
            row: 16,
            cols: 30,
            rows: 8,
        };
        assert_eq!(
            runtime.rects().collect::<Vec<_>>(),
            vec![(left, full_rect(&runtime)), (right, clamped)]
        );
        let record = runtime.float_record("work").unwrap();
        assert_eq!(
            (record.col, record.row, record.cols, record.rows),
            (50, 16, 30, 8)
        );
        assert_eq!(runtime.active_pane_count(), 2);
        assert_eq!(
            (runtime.panes[&right].cols, runtime.panes[&right].rows),
            pty
        );

        assert!(runtime.end_float_drag());
        assert!(!runtime.update_float_drag(12, 6).unwrap());
        assert_eq!(
            runtime.rects().collect::<Vec<_>>(),
            vec![(left, full_rect(&runtime)), (right, clamped)]
        );

        assert!(runtime.begin_float_drag(65, 20));
        assert!(runtime.dock_float().unwrap());
        assert!(!runtime.update_float_drag(60, 20).unwrap());
        assert_eq!(runtime.rects().collect::<Vec<_>>(), tiled);
    }

    #[test]
    fn zooming_or_closing_the_floated_pane_ends_its_drag() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let left = runtime.focused_id();
        let right = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        let overlay = CellRect {
            col: 10,
            row: 4,
            cols: 30,
            rows: 8,
        };
        assert!(runtime.float_pane(right, overlay).unwrap());
        assert!(runtime.begin_float_drag(12, 6));
        runtime.focus(left);
        assert!(runtime.toggle_zoom().unwrap());
        assert!(!runtime.update_float_drag(17, 8).unwrap());
        assert_eq!(runtime.zoomed_pane(), Some(left));
        assert_eq!(
            runtime.rects().collect::<Vec<_>>(),
            vec![(left, full_rect(&runtime))]
        );

        assert!(runtime.toggle_zoom().unwrap());
        assert!(runtime.float_pane(right, overlay).unwrap());
        assert!(runtime.begin_float_drag(12, 6));
        assert!(runtime.close_focused().unwrap());
        assert!(!runtime.update_float_drag(17, 8).unwrap());
        assert_eq!(runtime.zoomed_pane(), None);
        assert_eq!(
            runtime.rects().collect::<Vec<_>>(),
            vec![(left, full_rect(&runtime))]
        );
    }

    #[test]
    fn toggle_float_lifts_the_pane_and_a_second_call_docks_it() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let only = runtime.focused_id();
        assert!(!runtime.toggle_float(only).unwrap());
        let left = only;
        let right = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        let tiled = runtime.rects().collect::<Vec<_>>();
        runtime.focus(right);
        assert!(runtime.toggle_zoom().unwrap());
        assert!(runtime.toggle_float(right).unwrap());
        assert_eq!(runtime.zoomed_pane(), None);
        assert_eq!(runtime.floated_pane(), Some(right));
        let overlay = CellRect {
            col: 10,
            row: 4,
            cols: 40,
            rows: 8,
        };
        assert_eq!(
            runtime.rects().collect::<Vec<_>>(),
            vec![(left, full_rect(&runtime)), (right, overlay)],
            "the menu float uses one inset overlay"
        );
        assert_eq!(runtime.active_pane_count(), 2);
        assert!(runtime.toggle_float(right).unwrap());
        assert_eq!(runtime.floated_pane(), None);
        assert_eq!(runtime.rects().collect::<Vec<_>>(), tiled);
    }

    #[test]
    fn opening_a_space_applies_the_saved_overlay_and_a_later_refresh_keeps_a_move() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let left = runtime.focused_id();
        let right = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        let overlay = CellRect {
            col: 10,
            row: 4,
            cols: 30,
            rows: 8,
        };
        assert!(runtime.float_pane(right, overlay).unwrap());
        let mut records = SavedFloats::default();
        runtime.sync_saved_float("work", &mut records);
        assert_eq!(records.floats.len(), 1);
        let saved = &records.floats[0];
        assert_eq!(saved.space, "work");
        assert_eq!(saved.session, "default");
        assert_eq!(
            (saved.window_slot, saved.pane_slot),
            (0, 1),
            "the record names the window and the depth-first pane"
        );
        assert_eq!(
            (saved.col, saved.row, saved.cols, saved.rows),
            (10, 4, 30, 8)
        );

        assert!(runtime.dock_float().unwrap());
        assert!(
            runtime.apply_open_space_float("work", &records).unwrap(),
            "opening the space applies the saved overlay"
        );
        assert_eq!(
            runtime.rects().collect::<Vec<_>>(),
            vec![(left, full_rect(&runtime)), (right, overlay)]
        );
        assert_eq!(runtime.active_pane_count(), 2);

        assert!(runtime.move_float(20, 6).unwrap());
        let moved = CellRect {
            col: 20,
            row: 6,
            cols: 30,
            rows: 8,
        };
        assert!(
            !runtime.apply_open_space_float("work", &records).unwrap(),
            "a later layout refresh leaves the moved overlay"
        );
        assert_eq!(
            runtime.rects().collect::<Vec<_>>(),
            vec![(left, full_rect(&runtime)), (right, moved)],
            "a later layout refresh does not snap the overlay back"
        );

        assert!(runtime.dock_float().unwrap());
        runtime.sync_saved_float("work", &mut records);
        assert!(
            records.floats.is_empty(),
            "docking drops this window's saved overlay"
        );
    }

    #[test]
    fn split_after_a_float_drops_the_saved_slot() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let left = runtime.focused_id();
        let right = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        let overlay = CellRect {
            col: 10,
            row: 4,
            cols: 30,
            rows: 8,
        };
        assert!(runtime.float_pane(right, overlay).unwrap());
        let mut records = SavedFloats::default();
        runtime.sync_saved_float("work", &mut records);
        assert_eq!(records.floats[0].pane_slot, 1);

        runtime.focus(left);
        let inserted = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        assert_eq!(runtime.floated_pane(), None, "a split docks the overlay");
        let order = runtime.active_pane_ids();
        assert_eq!(
            order.get(1).copied(),
            Some(inserted),
            "the saved slot now names the pane the split inserted"
        );
        assert_ne!(order.get(1).copied(), Some(right));

        runtime.sync_saved_float("work", &mut records);
        assert!(
            records.floats.is_empty(),
            "the layout edit drops the saved overlay"
        );
        assert!(
            !runtime.apply_open_space_float("work", &records).unwrap(),
            "reopening does not restore the old slot"
        );
        assert_eq!(runtime.floated_pane(), None);
        assert!(runtime.rects().all(|(_, rect)| rect != overlay));
    }

    #[test]
    fn reorder_after_a_float_drops_the_saved_window() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let overlay = CellRect {
            col: 10,
            row: 4,
            cols: 30,
            rows: 8,
        };
        let right = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        runtime.new_tab("/bin/sh", &[]).unwrap();
        runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        runtime.select_tab(0).unwrap();
        assert!(runtime.float_pane(right, overlay).unwrap());
        let mut records = SavedFloats::default();
        runtime.sync_saved_float("work", &mut records);
        assert_eq!(records.floats[0].window_slot, 0);
        assert_eq!(records.floats[0].pane_slot, 1);

        let prior = runtime.floated_window_slot();
        assert_eq!(prior, Some(0));
        assert!(runtime.reorder_tab(0, 1).unwrap());
        assert_eq!(runtime.floated_pane(), None, "a reorder docks the overlay");
        assert_eq!(runtime.selected_tab_index(), 1);
        runtime.sync_saved_float_window("work", &mut records, prior);
        assert!(records.floats.is_empty(), "the old window slot is cleared");
        runtime.select_tab(0).unwrap();
        assert!(
            !runtime.apply_open_space_float("work", &records).unwrap(),
            "the tab that slid into the old slot does not float"
        );
        runtime.select_tab(1).unwrap();
        assert!(!runtime.apply_open_space_float("work", &records).unwrap());
        assert_eq!(runtime.floated_pane(), None);
    }

    #[test]
    fn close_after_a_float_drops_the_saved_window() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let overlay = CellRect {
            col: 10,
            row: 4,
            cols: 30,
            rows: 8,
        };
        runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        runtime.new_tab("/bin/sh", &[]).unwrap();
        let right = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        assert!(runtime.float_pane(right, overlay).unwrap());
        let mut records = SavedFloats::default();
        runtime.sync_saved_float("work", &mut records);
        assert_eq!(records.floats[0].window_slot, 1);

        let prior = runtime.floated_window_slot();
        assert_eq!(prior, Some(1));
        assert!(runtime.close_tab().unwrap());
        assert_eq!(runtime.tab_count(), 1);
        assert_eq!(
            runtime.floated_pane(),
            None,
            "closing the tab drops the overlay"
        );
        assert!(
            runtime.sync_float_after_tab_edit("work", &mut records, prior.unwrap()),
            "the closed tab's saved overlay is dropped"
        );
        assert!(records.floats.is_empty());
        assert!(
            !runtime.apply_open_space_float("work", &records).unwrap(),
            "the remaining tab does not restore the closed slot"
        );
        assert_eq!(runtime.floated_pane(), None);
    }

    #[test]
    fn close_of_the_floated_pane_drops_the_saved_slot() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let left = runtime.focused_id();
        let right = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        let overlay = CellRect {
            col: 10,
            row: 4,
            cols: 30,
            rows: 8,
        };
        assert!(runtime.float_pane(right, overlay).unwrap());
        let mut records = SavedFloats::default();
        runtime.sync_saved_float("work", &mut records);
        assert_eq!(records.floats[0].pane_slot, 1);
        runtime.focus(right);
        assert!(runtime.close_focused().unwrap());
        assert_eq!(runtime.floated_pane(), None);
        assert_eq!(runtime.focused_id(), left);
        runtime.sync_saved_float("work", &mut records);
        assert!(
            records.floats.is_empty(),
            "closing the floated pane drops its saved slot"
        );
        assert!(!runtime.apply_open_space_float("work", &records).unwrap());
        assert_eq!(runtime.floated_pane(), None);
    }

    #[test]
    fn floated_window_slot_follows_the_overlay_off_the_selected_tab() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let right = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        runtime.new_tab("/bin/sh", &[]).unwrap();
        runtime.select_tab(0).unwrap();
        let overlay = CellRect {
            col: 10,
            row: 4,
            cols: 30,
            rows: 8,
        };
        assert!(runtime.float_pane(right, overlay).unwrap());
        assert_eq!(runtime.floated_window_slot(), Some(0));
        assert!(runtime.select_tab(1).unwrap());
        assert_eq!(
            runtime.floated_pane(),
            None,
            "the overlay is not on this tab"
        );
        assert_eq!(
            runtime.floated_window_slot(),
            Some(0),
            "the overlay's tab is still known after leaving it"
        );
    }

    #[test]
    fn closing_an_earlier_tab_rekeys_the_saved_overlay() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        runtime.new_tab("/bin/sh", &[]).unwrap();
        let right = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        let overlay = CellRect {
            col: 10,
            row: 4,
            cols: 30,
            rows: 8,
        };
        assert!(runtime.float_pane(right, overlay).unwrap());
        let mut records = SavedFloats::default();
        runtime.sync_saved_float("work", &mut records);
        assert_eq!(records.floats[0].window_slot, 1);
        let prior = runtime.floated_window_slot().unwrap();
        assert_eq!(prior, 1);
        assert!(runtime.close_tab_at(0).unwrap());
        assert_eq!(runtime.tab_count(), 1);
        assert_eq!(
            runtime.floated_window_slot(),
            Some(0),
            "closing an earlier tab moves the overlay"
        );
        assert!(
            runtime.sync_float_after_tab_edit("work", &mut records, prior),
            "the saved overlay follows the tab"
        );
        assert_eq!(records.floats.len(), 1);
        assert_eq!(records.floats[0].window_slot, 0);
        assert_eq!(records.floats[0].pane_slot, 1);
        assert!(runtime.dock_float().unwrap());
        assert!(
            runtime.apply_open_space_float("work", &records).unwrap(),
            "the rekeyed record restores the overlay"
        );
        assert_eq!(runtime.floated_pane(), Some(right));
    }

    #[test]
    fn zoom_is_a_noop_on_a_single_pane() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        assert!(!runtime.toggle_zoom().unwrap());
        assert_eq!(runtime.zoomed_pane(), None);
    }

    #[test]
    fn seed_tab_and_focus_selects_pane_and_clears_zoom() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let first = runtime.focused_id();
        let second = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        runtime.new_tab("/bin/sh", &[]).unwrap();
        let third = runtime.focused_id();
        runtime.select_tab(0).unwrap();
        runtime.focus(second);
        assert!(runtime.toggle_zoom().unwrap());
        assert!(runtime.zoomed_pane().is_some());

        runtime.seed_tab_and_focus(1, Some(third)).unwrap();
        assert_eq!(
            runtime.tab_infos().iter().position(|tab| tab.selected),
            Some(1)
        );
        assert_eq!(runtime.focused_id(), third);
        assert_eq!(runtime.zoomed_pane(), None);

        runtime.seed_tab_and_focus(0, Some(second)).unwrap();
        assert_eq!(
            runtime.tab_infos().iter().position(|tab| tab.selected),
            Some(0)
        );
        assert_eq!(runtime.focused_id(), second);
        assert_eq!(runtime.zoomed_pane(), None);

        runtime.seed_tab_and_focus(9, Some(first)).unwrap();
        assert_eq!(
            runtime.tab_infos().iter().position(|tab| tab.selected),
            Some(0)
        );
        assert_eq!(runtime.focused_id(), first);
    }

    #[test]
    fn resize_while_zoomed_keeps_the_single_projection() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        assert!(runtime.toggle_zoom().unwrap());
        runtime.resize(100, 30).unwrap();
        let zoomed: Vec<_> = runtime.rects().collect();
        assert_eq!(zoomed, vec![(runtime.focused_id(), full_rect(&runtime))]);
    }

    #[test]
    fn split_and_retile_leave_zoom_first() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        assert!(runtime.toggle_zoom().unwrap());
        runtime
            .split_focused("/bin/sh", &[], Axis::Vertical, 0.5)
            .unwrap();
        assert_eq!(runtime.zoomed_pane(), None);
        assert_eq!(runtime.rects().count(), 3);

        assert!(runtime.toggle_zoom().unwrap());
        assert!(runtime.ensure_even_columns("/bin/sh", &[], 3).unwrap());
        assert_eq!(runtime.zoomed_pane(), None);
        assert_eq!(runtime.rects().count(), 3);
    }

    #[test]
    fn closing_the_zoomed_pane_clears_zoom() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let left = runtime.focused_id();
        runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        assert!(runtime.toggle_zoom().unwrap());
        assert!(runtime.close_focused().unwrap());
        assert_eq!(runtime.zoomed_pane(), None);
        assert_eq!(
            runtime.rects().collect::<Vec<_>>(),
            vec![(left, full_rect(&runtime))]
        );
    }

    #[test]
    fn focus_moves_leave_zoom() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let left = runtime.focused_id();
        let right = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        assert!(runtime.toggle_zoom().unwrap());
        assert!(runtime.focus(right), "focusing the zoomed pane keeps zoom");
        assert_eq!(runtime.zoomed_pane(), Some(right));

        assert!(runtime.focus_neighbor(FocusDirection::Left));
        assert_eq!(runtime.focused_id(), left);
        assert_eq!(runtime.zoomed_pane(), None);
        assert_eq!(runtime.rects().count(), 2);

        assert!(runtime.toggle_zoom().unwrap());
        assert!(runtime.focus(right));
        assert_eq!(runtime.zoomed_pane(), None);
        assert_eq!(runtime.rects().count(), 2);
    }

    #[test]
    fn focus_session_row_switches_tabs_and_unzooms_without_retiling() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let first = runtime.focused_id();
        let second = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        assert_eq!(runtime.active_pane_ids(), vec![first, second]);
        let layout = runtime.active_layout();
        assert!(runtime.toggle_zoom().unwrap());
        assert_eq!(runtime.zoomed_pane(), Some(second));
        assert!(runtime.focus_session_row(0, 1));
        assert_eq!(runtime.focused_id(), second);
        assert_eq!(
            runtime.zoomed_pane(),
            Some(second),
            "the pane already on screen stays zoomed"
        );
        assert!(runtime.focus_session_row(0, 0));
        assert_eq!(runtime.focused_id(), first);
        assert_eq!(runtime.zoomed_pane(), None, "a hidden pane comes back");
        assert_eq!(runtime.active_layout(), layout, "focus does not retile");

        runtime.new_tab("/bin/sh", &[]).unwrap();
        let third = runtime.focused_id();
        assert!(runtime.focus_session_row(0, 0));
        assert_eq!(runtime.selected_tab_index(), 0);
        assert_eq!(runtime.focused_id(), first);
        assert!(runtime.focus_session_row(1, 0));
        assert_eq!(runtime.selected_tab_index(), 1);
        assert_eq!(runtime.focused_id(), third);
        assert!(!runtime.focus_session_row(9, 0));
        assert_eq!(runtime.focused_id(), third, "an unknown tab is left alone");
        assert!(!runtime.focus_session_row(1, 4));
        assert_eq!(runtime.focused_id(), third, "an unknown pane is left alone");
    }

    #[test]
    fn zoom_follows_its_tab_across_tab_switches_and_dies_with_it() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let right = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        assert!(runtime.toggle_zoom().unwrap());

        runtime.new_tab("/bin/sh", &[]).unwrap();
        assert_eq!(runtime.rects().count(), 1);
        assert_ne!(runtime.rects().next().unwrap().0, right);
        let tabs = runtime.tab_infos();
        assert!(
            tabs[0].zoomed && !tabs[1].zoomed,
            "marker stays on the zoomed tab"
        );
        assert!(
            !runtime.toggle_zoom().unwrap(),
            "single-pane tab: nothing to zoom"
        );
        assert_eq!(
            runtime.zoomed_pane(),
            Some(right),
            "the other tab's zoom survives"
        );

        assert!(runtime.select_tab(0).unwrap());
        assert_eq!(
            runtime.rects().collect::<Vec<_>>(),
            vec![(right, full_rect(&runtime))]
        );

        assert!(runtime.close_tab_at(0).unwrap());
        assert_eq!(runtime.zoomed_pane(), None);
    }

    #[test]
    fn spatial_focus_navigation_and_close_follow_visible_layout() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let left = runtime.focused_id();
        let upper_right = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        let lower_right = runtime
            .split_focused("/bin/sh", &[], Axis::Vertical, 0.5)
            .unwrap();
        assert_eq!(runtime.focused_id(), lower_right);

        assert!(runtime.focus_neighbor(FocusDirection::Up));
        assert_eq!(runtime.focused_id(), upper_right);
        assert!(runtime.focus_neighbor(FocusDirection::Left));
        assert_eq!(runtime.focused_id(), left);
        assert!(runtime.focus_neighbor(FocusDirection::Right));
        assert_eq!(runtime.focused_id(), upper_right);
        assert!(runtime.focus_neighbor(FocusDirection::Down));
        assert_eq!(runtime.focused_id(), lower_right);

        assert!(runtime.close_focused().unwrap());
        assert_eq!(runtime.pane_count(), 2);
        assert_ne!(runtime.focused_id(), lower_right);
        assert!(runtime.focus(runtime.focused_id()));
    }

    #[cfg(unix)]
    #[test]
    fn split_inherits_cwd_via_proc_pid() {
        // Spawn a shell that stays in a known directory (no OSC 7 required).
        let tmp = std::env::temp_dir().join(format!("prism-split-cwd-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        // The kernel reports a process cwd in canonical form. On macOS the
        // temp dir lives under the `/var -> /private/var` symlink, so compare
        // against the resolved path (a no-op where temp_dir is already real).
        let tmp = std::fs::canonicalize(&tmp).unwrap();
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        // Drive the first shell into tmp with an explicit cd.
        let cd = format!("cd {}\n", tmp.display());
        runtime.focused_mut().send_bytes(cd.into_bytes()).unwrap();
        // Wait until /proc reflects the cwd (shell processed cd).
        let first_id = runtime.focused_id();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let _ = runtime.drain_all();
            let pane = runtime.panes.get(&first_id).unwrap();
            if pane.cwd_for_split().as_ref().is_some_and(|p| p == &tmp) {
                break;
            }
            if std::time::Instant::now() > deadline {
                let got = pane.cwd_for_split();
                let _ = std::fs::remove_dir_all(&tmp);
                panic!("timed out waiting for shell cwd; got {got:?}");
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let new_pane = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        // New child should start with cwd = tmp; verify via /proc while dir still exists.
        let new = runtime.panes.get(&new_pane).unwrap();
        let pid = new.child_pid().expect("pid");
        let link = prismattyc_mux::procinfo::cwd_of(pid).expect("cwd");
        assert_eq!(link, tmp, "split child must inherit focused pane cwd");
        drop(runtime);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(unix)]
    #[test]
    fn background_output_sets_badge_and_focus_clears_it() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let first = runtime.focused_id();
        let second = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        runtime.focus(first);
        runtime.focus(second);
        runtime.panes.get_mut(&second).unwrap().unseen_output = false;
        runtime.panes.get_mut(&second).unwrap().last_output_at =
            Some(Instant::now() - QUIET_GAP - Duration::from_millis(20));
        runtime
            .panes
            .get(&second)
            .unwrap()
            .send_bytes(b"printf 'BACKGROUND_BADGE\n'\n".to_vec())
            .unwrap();
        runtime.focus(first);
        drain_until(&mut runtime, "BACKGROUND_BADGE");

        assert!(runtime.panes[&second].unseen_output);
        assert_eq!(runtime.unseen_count(), 1);
        assert!(runtime.focus(second));
        assert!(!runtime.panes[&second].unseen_output);
        assert_eq!(runtime.unseen_count(), 0);
    }

    /// Output the host itself causes (a resize it asked for, as when a saved
    /// floating pane is laid out again on reopen) does not badge a hidden pane;
    /// real output after the quiet window still does.
    #[cfg(unix)]
    #[test]
    fn a_resize_echo_does_not_badge_but_later_output_does() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let first = runtime.focused_id();
        let second = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        runtime.focus(first);
        let pane = runtime.panes.get_mut(&second).unwrap();
        pane.unseen_output = false;
        pane.last_output_at = Some(Instant::now() - QUIET_GAP - Duration::from_millis(20));
        pane.resize_guest(30, 20).unwrap();
        pane.send_bytes(b"printf 'AFTER_RESIZE\n'\n".to_vec())
            .unwrap();
        drain_until(&mut runtime, "AFTER_RESIZE");
        assert!(
            !runtime.panes[&second].unseen_output,
            "the host's own resize must not read as new output"
        );

        let pane = runtime.panes.get_mut(&second).unwrap();
        pane.output_quiet_until = Some(Instant::now() - Duration::from_millis(1));
        pane.last_output_at = Some(Instant::now() - QUIET_GAP - Duration::from_millis(20));
        pane.send_bytes(b"printf 'REAL_OUTPUT\n'\n".to_vec())
            .unwrap();
        drain_until(&mut runtime, "REAL_OUTPUT");
        assert!(
            runtime.panes[&second].unseen_output,
            "real output still badges"
        );
    }

    #[test]
    fn output_marks_pane_active_and_activity_decays() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let first = runtime.focused_id();
        runtime
            .focused()
            .send_bytes(b"printf 'ACTIVE_MARK\\n'\n".to_vec())
            .unwrap();
        drain_until(&mut runtime, "ACTIVE_MARK");

        // Focused panes count as active too — unlike the unseen badge.
        let pane = runtime.panes.get(&first).unwrap();
        let stamped = pane.last_output_at.expect("stamped on content change");
        assert!(pane.is_active_at(stamped));
        assert!(pane.is_active_at(stamped + ACTIVE_WINDOW));
        assert!(!pane.is_active_at(stamped + ACTIVE_WINDOW + Duration::from_millis(1)));
        assert!(!pane.unseen_output, "focused output must not set unseen");
        assert_eq!(runtime.active_count(), 1);
    }

    #[test]
    fn mail_attention_is_independent_of_unseen_and_survives_focus() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let focused = runtime.focused_id();
        assert_eq!(runtime.mail_depth_total(), 0);
        assert!(runtime.apply_mail_attention(focused.get(), 2));
        assert_eq!(runtime.panes[&focused].mail_depth, 2);
        assert!(!runtime.panes[&focused].unseen_output);
        assert_eq!(runtime.mail_depth_total(), 2);
        runtime.panes.get_mut(&focused).unwrap().unseen_output = true;
        assert_eq!(runtime.panes[&focused].mail_depth, 2);
        assert!(runtime.apply_mail_attention(focused.get(), 0));
        assert_eq!(runtime.panes[&focused].mail_depth, 0);
        assert!(runtime.panes[&focused].unseen_output);
        assert!(!runtime.apply_mail_attention(focused.get(), 0));
    }

    #[test]
    fn take_mail_rises_skips_baseline_then_reports_increase() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let focused = runtime.focused_id();
        assert!(runtime.apply_mail_attention(focused.get(), 1));
        let mut last = std::collections::BTreeMap::new();
        assert!(runtime.take_mail_rises(&mut last).is_empty());
        assert!(runtime.apply_mail_attention(focused.get(), 3));
        let rises = runtime.take_mail_rises(&mut last);
        assert_eq!(rises.len(), 1);
        assert_eq!(rises[0].1, 3);
        assert!(runtime.take_mail_rises(&mut last).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn reopening_log_pane_restores_output_without_replaying_alerts() {
        let server = private_mux_server();
        let created = prismattyc_process::spawn(prismattyc_process::capture_command(mux_binary("pmux"))
            .arg("--socket")
            .arg(&server.socket)
            .args([
                "new", "--no-attach", "alerts", "--", "/bin/sh", "-c",
                "printf '\\007\\033]9;old alert\\007OLD_OUTPUT\\n'; while IFS= read -r label; do printf '\\007\\033]9;%s\\007%s\\n' \"$label\" \"$label\"; done",
            ])).and_then(std::process::Child::wait_with_output)
            .unwrap();
        assert!(created.status.success(), "{created:?}");

        // Wait for the server to retain the initial output before attaching.
        let deadline = Instant::now() + Duration::from_secs(6);
        loop {
            let output = prismattyc_process::spawn(
                prismattyc_process::capture_command(mux_binary("pmux"))
                    .arg("--socket")
                    .arg(&server.socket)
                    .args(["attach", "alerts", "--json"]),
            )
            .and_then(std::process::Child::wait_with_output)
            .unwrap();
            if String::from_utf8_lossy(&output.stdout).contains("OLD_OUTPUT") {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "initial output missing: {output:?}"
            );
            thread::sleep(Duration::from_millis(10));
        }

        // Each new replica follows the same attach path used on Space return.
        // The second attach also restores the previous iteration's live alert.
        for iteration in 0..2 {
            let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
            // Synchronous promotion, as with the async connect opt-out.
            runtime.set_async_connect(false);
            let pane = runtime.focused_id();
            assert!(runtime
                .promote_to_log_replica(pane, "alerts", "alerts", &server.socket, None)
                .unwrap());
            let previous = if iteration == 0 {
                "OLD_OUTPUT"
            } else {
                "LIVE_0"
            };
            let deadline = Instant::now() + Duration::from_secs(6);
            loop {
                runtime.drain_all();
                assert!(runtime.take_pending_bells().is_empty(), "replayed BEL");
                assert!(
                    runtime.take_pending_attentions().is_empty(),
                    "replayed attention"
                );
                let screen = runtime.focused_mut().emulator.screen();
                let text: String = (0..screen.rows())
                    .flat_map(|row| screen.row(row).unwrap().iter().map(|cell| cell.character))
                    .collect();
                if text.contains(previous) {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "replay did not restore {previous}"
                );
                thread::sleep(Duration::from_millis(10));
            }

            let label = format!("LIVE_{iteration}");
            runtime
                .focused_mut()
                .send_bytes(format!("{label}\n").into_bytes())
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(6);
            let mut rang = false;
            let mut attention = false;
            while !(rang && attention) {
                runtime.drain_all();
                rang |= runtime.take_pending_bells().contains(&pane);
                attention |= runtime
                    .take_pending_attentions()
                    .iter()
                    .any(|(id, message)| *id == pane && message == &label);
                assert!(Instant::now() < deadline, "new alerts were suppressed");
                thread::sleep(Duration::from_millis(10));
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn bell_surfaces_per_pane_through_drain() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let pane = runtime.focused_id();
        assert!(runtime.take_pending_bells().is_empty());
        runtime
            .focused_mut()
            .send_bytes(b"printf '\\a'\n".to_vec())
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(6);
        let mut rang = false;
        while Instant::now() < deadline {
            let _ = runtime.drain_all();
            if runtime.take_pending_bells().contains(&pane) {
                rang = true;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(rang, "BEL from the child must surface per pane");
        assert!(runtime.take_pending_bells().is_empty(), "take drains");
    }

    #[test]
    fn pane_tab_title_names_the_owning_tab() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let pane = runtime.focused_id();
        let window = runtime.active_window_id();
        runtime.rename_window(window, "ops").unwrap();
        assert_eq!(runtime.pane_tab_title(pane).as_deref(), Some("ops"));
    }

    #[test]
    fn pinned_title_ignores_osc_until_cleared() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let pane = runtime.focused_id();
        assert!(accept_osc_title(false, &None, &Some("Spaces UX".into())));
        runtime.set_pane_title(pane, Some("fable-pc".into()));
        let current = runtime.pane_title(pane).map(str::to_string);
        assert_eq!(current.as_deref(), Some("fable-pc"));
        assert!(!accept_osc_title(true, &current, &Some("Spaces UX".into())));
        runtime.set_pane_title(pane, Some("   ".into()));
        assert_eq!(runtime.pane_title(pane), None);
        assert!(accept_osc_title(false, &None, &Some("Spaces UX".into())));
    }

    #[test]
    fn server_snapshot_pin_blocks_osc_after_host_restart() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let pane = runtime.focused_id();
        runtime.apply_server_pane_title(pane, "build server", true);
        let current = runtime.pane_title(pane).map(str::to_string);
        assert_eq!(current.as_deref(), Some("build server"));
        assert!(
            !accept_osc_title(true, &current, &Some("Spaces UX".into())),
            "a restarted host must adopt the server pin before OSC drain"
        );
        runtime.apply_server_pane_title(pane, "", false);
        assert_eq!(runtime.pane_title(pane), None);
        assert!(accept_osc_title(false, &None, &Some("Spaces UX".into())));
    }

    #[test]
    fn pane_title_from_osc_keeps_labels_and_drops_attach_chrome() {
        assert_eq!(pane_title_from_osc("  build  "), Some("build".into()));
        assert_eq!(
            pane_title_from_osc("build — 2 mail"),
            Some("build".into()),
            "mail suffix is chrome"
        );
        assert_eq!(pane_title_from_osc("pmux: grok-pc"), None);
        assert_eq!(pane_title_from_osc("pmux: grok-pc — 3 mail"), None);
        assert_eq!(pane_title_from_osc("pmux-attach"), None);
        assert_eq!(pane_title_from_osc(""), None);
        assert_eq!(
            pane_title_from_osc("a — b mail"),
            Some("a — b mail".into()),
            "only a numeric mail suffix is stripped"
        );
        assert_eq!(
            pane_title_from_osc("brandan@nexus: ~"),
            Some("brandan@nexus: ~".into()),
            "a local shell title passes through"
        );
    }

    #[test]
    fn host_pane_env_marks_nested_attach() {
        let env = super::host_pane_env();
        assert_eq!(env.get("PRISMATTYC_HOST").map(String::as_str), Some("1"));
    }

    #[test]
    fn tab_infos_carry_handle_titles_for_multi_pane_tabs() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        assert!(
            runtime.tab_infos()[0].handle_titles.is_empty(),
            "single pane: no handles"
        );
        let only = runtime.focused_id();
        runtime.set_pane_title(only, Some("solo".into()));
        assert_eq!(
            runtime.tab_infos()[0].pane_title.as_deref(),
            Some("solo"),
            "single-pane tab carries the pane title"
        );
        runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        let panes = runtime.tab_panes()[0].1.clone();
        runtime.set_pane_title(panes[1], Some("build".into()));
        runtime.set_pane_title(panes[0], Some("   ".into()));
        let info = &runtime.tab_infos()[0];
        assert_eq!(info.handles, 2);
        assert_eq!(
            info.handle_titles,
            vec!["pane 1".to_string(), "build".to_string()]
        );
        assert_eq!(
            info.handle_active.len(),
            info.handles,
            "handle_active matches handle count"
        );
        runtime.panes.get_mut(&panes[0]).unwrap().last_output_at = None;
        runtime.panes.get_mut(&panes[1]).unwrap().last_output_at = Some(Instant::now());
        assert_eq!(
            runtime.tab_infos()[0].handle_active,
            vec![false, true],
            "handle_active follows pane is_active()"
        );
        let focused = runtime.focused_id();
        let focused_title = runtime.pane_title(focused);
        assert_eq!(
            info.pane_title.as_deref(),
            focused_title,
            "selected multi-pane tab carries the focused pane OSC title"
        );
        assert_eq!(runtime.pane_title(panes[1]), Some("build"));
        assert_eq!(runtime.pane_title(panes[0]), None, "blank title clears");
    }

    #[test]
    fn tab_infos_aggregate_badges_per_window() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let first = runtime.focused_id();
        runtime.new_tab("/bin/sh", &[]).unwrap();
        runtime.panes.get_mut(&first).unwrap().unseen_output = true;
        let infos = runtime.tab_infos();
        assert_eq!(infos.len(), 2);
        assert!(infos[0].unseen);
        assert!(!infos[0].selected);
        assert!(infos[1].selected);
        assert!(!infos[1].unseen);
    }

    #[test]
    fn tab_switch_preserves_per_tab_focus() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let first_tab = runtime.active_window_id();
        let first_left = runtime.focused_id();
        let first_right = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        runtime.focus(first_right);
        let second_tab = runtime.new_tab("/bin/sh", &[]).unwrap();
        assert_ne!(second_tab, first_tab);
        let second_focus = runtime.focused_id();
        assert_eq!(runtime.tab_count(), 2);
        assert_eq!(runtime.pane_count(), 1);

        runtime.select_tab(0).unwrap();
        assert_eq!(runtime.active_window_id(), first_tab);
        assert_eq!(runtime.focused_id(), first_right);
        runtime.select_tab(1).unwrap();
        assert_eq!(runtime.focused_id(), second_focus);
        let _ = first_left;
    }

    #[test]
    fn move_pane_to_tab_preserves_identity_and_pty() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let first = runtime.focused_id();
        let second = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        runtime.new_tab("/bin/sh", &[]).unwrap();
        runtime.select_tab(0).unwrap();
        runtime.focus(second);
        assert!(runtime.pane_alive(second));
        runtime.move_focused_to_tab(1).unwrap();
        assert_eq!(runtime.focused_id(), second);
        assert!(runtime.pane_alive(second));
        assert_ne!(runtime.active_window_id(), runtime.window_ids_for_test()[0]);
        assert!(runtime
            .domain
            .window(runtime.active_window_id())
            .unwrap()
            .layout
            .contains_pane(second));
        assert!(!runtime
            .domain
            .window(runtime.window_ids_for_test()[0])
            .unwrap()
            .layout
            .contains_pane(second));
        let _ = first;
    }

    #[test]
    fn reorder_tab_swaps_strip_order_and_unzooms() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let first = runtime.active_window_id();
        runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        runtime.new_tab("/bin/sh", &[]).unwrap();
        let second = runtime.active_window_id();
        runtime.select_tab(0).unwrap();
        assert!(runtime.toggle_zoom().unwrap());
        assert!(runtime.reorder_tab(0, 1).unwrap());
        assert_eq!(runtime.window_ids_for_test(), vec![second, first]);
        assert_eq!(runtime.zoomed_pane(), None);
    }

    #[test]
    fn move_pane_to_new_tab_extracts_and_closes_empty_source() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let first = runtime.focused_id();
        let second = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        assert_eq!(runtime.tab_count(), 1);
        assert!(runtime.move_pane_to_new_tab(second).unwrap());
        assert_eq!(runtime.tab_count(), 2);
        assert_eq!(runtime.focused_id(), second);
        assert!(runtime
            .domain
            .window(runtime.active_window_id())
            .unwrap()
            .layout
            .contains_pane(second));
        assert!(runtime
            .domain
            .window(runtime.window_ids_for_test()[0])
            .unwrap()
            .layout
            .contains_pane(first));
    }

    #[test]
    fn join_focused_pane_uses_last_window() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let first = runtime.focused_id();
        let second = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        assert!(runtime.move_pane_to_new_tab(second).unwrap());
        assert_eq!(runtime.tab_count(), 2);
        assert!(runtime.join_focused_pane().unwrap());
        assert_eq!(runtime.tab_count(), 1);
        assert_eq!(runtime.focused_id(), second);
        let window = runtime.domain.window(runtime.active_window_id()).unwrap();
        assert!(window.layout.contains_pane(first));
        assert!(window.layout.contains_pane(second));
    }

    #[test]
    fn break_pane_on_a_single_pane_tab_is_a_noop() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let only = runtime.focused_id();
        let window = runtime.active_window_id();
        assert!(!runtime.move_pane_to_new_tab(only).unwrap());
        assert_eq!(runtime.tab_count(), 1);
        assert_eq!(runtime.active_window_id(), window);
        assert_eq!(runtime.focused_id(), only);
        assert!(!runtime.join_focused_pane().unwrap());
        assert_eq!(runtime.tab_count(), 1);
    }

    #[test]
    fn breaking_an_unfocused_pane_does_not_steal_source_focus() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let first = runtime.focused_id();
        let _second = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        let third = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        assert_eq!(runtime.focused_id(), third);
        assert!(runtime.move_pane_to_new_tab(first).unwrap());
        let src = runtime.window_ids_for_test()[0];
        assert_eq!(runtime.view.focused_pane(src), Some(third));
        assert_eq!(runtime.focused_id(), first);
    }

    #[test]
    fn breaking_the_focused_pane_retargets_source_focus() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let first = runtime.focused_id();
        let second = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        assert_eq!(runtime.focused_id(), second);
        assert!(runtime.move_pane_to_new_tab(second).unwrap());
        let src = runtime.window_ids_for_test()[0];
        assert_eq!(runtime.view.focused_pane(src), Some(first));
        assert_eq!(runtime.focused_id(), second);
    }

    #[test]
    fn join_focused_pane_drops_a_dead_last_window() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        runtime.new_tab("/bin/sh", &[]).unwrap();
        assert_eq!(runtime.tab_count(), 2);
        let dead = runtime.window_ids_for_test()[0];
        assert!(runtime.close_tab_at(0).unwrap());
        runtime.last_window = Some(dead);
        assert!(!runtime.join_focused_pane().unwrap());
        assert!(runtime.last_window.is_none());
        assert_eq!(runtime.tab_count(), 1);
    }

    /// Accessibility bounds for a tab must be where a click on that tab lands.
    #[test]
    fn tab_rects_are_where_the_strip_hit_finds_each_tab() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        runtime.new_tab("/bin/sh", &[]).unwrap();
        runtime.new_tab("/bin/sh", &[]).unwrap();
        let classic = HostGeom {
            cell_w: 10,
            cell_h: 16,
            window_pad: 6,
            slack_x: 0,
            slack_y: 0,
            pane_gap: 0,
            rail_gap: 0,
            inner_pad: 2,
            top_chrome_px: 32,
            pane_header_px: 0,
            scrollbar_gutter_px: 0,
            rail_side: RailSide::Off,
            rail_px: 0,
            rail_chip_cols: 0,
            sidebar_px: 0,
            chrome: ChromeGeom::CLASSIC,
        };
        runtime.set_geom(classic).unwrap();
        let stride = 600;
        let agree = |runtime: &MuxRuntime, stride: usize| {
            let rects = runtime.tab_rects(stride);
            assert_eq!(rects.len(), runtime.tab_count());
            for (index, rect) in rects.iter().enumerate() {
                let Some(rect) = rect else { continue };
                assert!(rect.w > 0 && rect.h > 0, "tab {index}: {rect:?}");
                for (x, y) in [
                    (rect.x, rect.y),
                    (rect.x + rect.w / 2, rect.y + rect.h / 2),
                    (rect.right() - 1, rect.y + rect.h - 1),
                ] {
                    let hit = runtime.tab_strip_hit(x, y, stride, false);
                    assert!(
                        matches!(hit, Some(StripHit::Tab { index: i, .. }) | Some(StripHit::Pane { tab: i, .. }) if i == index),
                        "tab {index} at ({x}, {y}) hit {hit:?}"
                    );
                }
                assert_eq!(
                    runtime.tab_strip_hit(rect.x, rect.y + rect.h, stride, false),
                    None
                );
            }
            rects
        };
        let rects = agree(&runtime, stride);
        assert!(rects.iter().all(Option::is_some), "{rects:?}");
        assert_eq!(rects[0].unwrap().x, effective_tab_end_pad(6, stride));

        // Graphite: the painted bar's chips; tabs that do not fit have none.
        runtime
            .set_geom(HostGeom {
                top_chrome_px: 40,
                chrome: ChromeGeom {
                    graphite: true,
                    scale_milli: 1000,
                },
                ..classic
            })
            .unwrap();
        let text = |label: &str| crate::graphite::TabText {
            label: label.into(),
            meta: None,
            dot: graphite_core::Dot::Idle,
            attention: false,
            selected: false,
        };
        let labels = [
            text("main"),
            text("logs"),
            text("a much longer third tab title"),
        ];
        let chrome = runtime.geom().chrome;
        let bar = |width| crate::graphite::bar_layout(chrome, width, 0, "default", &labels, "");
        assert_eq!(bar(stride).tabs.len(), 3);
        // The widest bar that leaves the last tab out but still shows the first.
        let narrow = (100..stride)
            .rev()
            .find(|&width| (1..3).contains(&bar(width).tabs.len()))
            .expect("some width drops a tab");
        for width in [stride, narrow] {
            runtime.set_graphite_bar(Some(bar(width)));
            let rects = agree(&runtime, width);
            assert!(rects[0].is_some(), "{width}: {rects:?}");
            assert_eq!(rects[2].is_none(), width == narrow, "{width}: {rects:?}");
        }
        runtime.set_graphite_bar(None);
        assert!(runtime.tab_rects(stride).iter().all(Option::is_none));
    }

    #[test]
    fn tab_strip_hit_chip_pane_handle_and_empty_end() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let first = runtime.focused_id();
        let second = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        runtime.new_tab("/bin/sh", &[]).unwrap();
        runtime.select_tab(0).unwrap();
        runtime
            .set_geom(HostGeom {
                cell_w: 10,
                cell_h: 16,
                window_pad: 0,
                slack_x: 0,
                slack_y: 0,
                pane_gap: 0,
                rail_gap: 0,
                inner_pad: 0,
                top_chrome_px: 32,
                pane_header_px: 0,
                scrollbar_gutter_px: 0,
                rail_side: RailSide::Off,
                rail_px: 0,
                rail_chip_cols: 0,
                sidebar_px: 0,
                chrome: ChromeGeom::CLASSIC,
            })
            .unwrap();
        let stride = 200;
        assert_eq!(
            runtime.tab_strip_hit(5, 20, stride, false),
            Some(StripHit::Pane {
                tab: 0,
                pane: first,
                handle: 0,
            })
        );
        assert_eq!(
            runtime.tab_strip_hit(15, 20, stride, false),
            Some(StripHit::Pane {
                tab: 0,
                pane: second,
                handle: 1,
            })
        );
        assert_eq!(
            runtime.tab_strip_hit(5, 4, stride, false),
            Some(StripHit::Tab {
                index: 0,
                close: false
            }),
            "title row is the tab, not a handle"
        );
        let (x0, width) = tab_slot_bounds(0, 2, stride, 0, 0).unwrap();
        let close = tab_close_left(x0, width, 10).unwrap();
        assert_eq!(
            runtime.tab_strip_hit(close, 4, stride, false),
            Some(StripHit::Tab {
                index: 0,
                close: true
            }),
            "title-row close glyph is hittable"
        );
        assert_eq!(
            runtime.tab_strip_hit(x0 + 30, 20, stride, false),
            Some(StripHit::Tab {
                index: 0,
                close: false
            }),
            "empty handle-row space selects the owning tab"
        );
        let mid = x0 + width / 2;
        assert_eq!(
            runtime.tab_strip_hit(mid, 4, stride, false),
            Some(StripHit::Tab {
                index: 0,
                close: false
            })
        );
        assert_eq!(
            runtime.tab_strip_hit(stride - 1, 4, stride, true),
            Some(StripHit::EmptyEnd)
        );
        assert_eq!(
            runtime.tab_strip_hit(stride - 1, 20, stride, true),
            Some(StripHit::EmptyEnd)
        );
        assert_eq!(runtime.tab_strip_hit(mid, 40, stride, false), None);
        // Moving the strip below a top rail preserves title, close, and handle hits.
        let mut geom = runtime.geom();
        geom.rail_side = RailSide::Top;
        geom.rail_px = 48;
        runtime.set_geom(geom).unwrap();
        assert_eq!(runtime.tab_strip_hit(mid, 4, stride, false), None);
        assert_eq!(runtime.tab_strip_hit(mid, 47, stride, false), None);
        assert_eq!(
            runtime.tab_strip_hit(close, 52, stride, false),
            Some(StripHit::Tab {
                index: 0,
                close: true
            })
        );
        assert_eq!(
            runtime.tab_strip_hit(15, 68, stride, false),
            Some(StripHit::Pane {
                tab: 0,
                pane: second,
                handle: 1
            })
        );
        assert_eq!(
            runtime.tab_strip_hit(stride - 1, 52, stride, true),
            Some(StripHit::EmptyEnd)
        );
        assert_eq!(runtime.tab_strip_hit(mid, 80, stride, false), None);
    }

    #[test]
    fn tab_strip_content_and_hits_follow_pane_padding() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let first = runtime.focused_id();
        let second = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        runtime.new_tab("/bin/sh", &[]).unwrap();
        runtime.select_tab(0).unwrap();
        runtime
            .set_geom(HostGeom {
                cell_w: 10,
                cell_h: 16,
                window_pad: 0,
                slack_x: 0,
                slack_y: 0,
                pane_gap: 0,
                rail_gap: 0,
                inner_pad: 16,
                top_chrome_px: 32,
                pane_header_px: 0,
                scrollbar_gutter_px: 0,
                rail_side: RailSide::Off,
                rail_px: 0,
                rail_chip_cols: 0,
                sidebar_px: 0,
                chrome: ChromeGeom::CLASSIC,
            })
            .unwrap();

        let stride = 200;
        let (x0, width) = tab_slot_bounds(0, 2, stride, 0, 0).unwrap();
        assert_eq!(
            tab_close_left_with_inset(x0, width, 10, 16),
            Some(x0 + width - 10 - 16)
        );
        assert_eq!(
            runtime.tab_strip_hit(x0 + 15, 20, stride, false),
            Some(StripHit::Tab {
                index: 0,
                close: false
            }),
            "left inset remains part of the tab, not the first pane handle"
        );
        assert_eq!(
            runtime.tab_strip_hit(x0 + 16, 20, stride, false),
            Some(StripHit::Pane {
                tab: 0,
                pane: first,
                handle: 0,
            })
        );
        assert_eq!(
            runtime.tab_strip_hit(x0 + 31, 20, stride, false),
            Some(StripHit::Pane {
                tab: 0,
                pane: second,
                handle: 1,
            })
        );
        let close = tab_close_left_with_inset(x0, width, 10, 16).unwrap();
        assert_eq!(
            runtime.tab_strip_hit(close - 1, 4, stride, false),
            Some(StripHit::Tab {
                index: 0,
                close: false
            })
        );
        assert_eq!(
            runtime.tab_strip_hit(close, 4, stride, false),
            Some(StripHit::Tab {
                index: 0,
                close: true
            })
        );
    }

    #[test]
    fn one_tab_split_shows_strip_and_moves_pane_to_new_tab() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let first = runtime.focused_id();
        let second = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        assert_eq!(runtime.tab_count(), 1);
        assert!(runtime.tab_strip_needed());
        runtime
            .set_geom(HostGeom {
                cell_w: 10,
                cell_h: 16,
                window_pad: 0,
                slack_x: 0,
                slack_y: 0,
                pane_gap: 0,
                rail_gap: 0,
                inner_pad: 0,
                top_chrome_px: 16,
                pane_header_px: 0,
                scrollbar_gutter_px: 0,
                rail_side: RailSide::Off,
                rail_px: 0,
                rail_chip_cols: 0,
                sidebar_px: 0,
                chrome: ChromeGeom::CLASSIC,
            })
            .unwrap();
        assert_eq!(
            runtime.tab_strip_hit(5, 4, 200, true),
            Some(StripHit::Pane {
                tab: 0,
                pane: first,
                handle: 0,
            })
        );
        assert_eq!(
            runtime.tab_strip_hit(199, 4, 200, true),
            Some(StripHit::EmptyEnd)
        );
        assert!(runtime.move_pane_to_new_tab(second).unwrap());
        assert_eq!(runtime.tab_count(), 2);
        assert!(runtime
            .domain
            .window(runtime.window_ids_for_test()[0])
            .unwrap()
            .layout
            .contains_pane(first));
    }

    #[test]
    fn move_last_pane_to_other_tab_closes_source() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let first = runtime.focused_id();
        runtime.new_tab("/bin/sh", &[]).unwrap();
        let second = runtime.focused_id();
        runtime.select_tab(0).unwrap();
        runtime.focus(first);
        assert!(runtime.move_focused_to_tab(1).unwrap());
        assert_eq!(runtime.tab_count(), 1);
        assert!(runtime
            .domain
            .window(runtime.active_window_id())
            .unwrap()
            .layout
            .contains_pane(first));
        assert!(runtime
            .domain
            .window(runtime.active_window_id())
            .unwrap()
            .layout
            .contains_pane(second));
    }

    #[test]
    fn move_pane_clears_zoom_on_inactive_tab() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        assert!(runtime.toggle_zoom().unwrap());
        runtime.new_tab("/bin/sh", &[]).unwrap();
        let other = runtime.focused_id();
        runtime.select_tab(0).unwrap();
        assert!(runtime.zoomed_pane().is_some());
        runtime.select_tab(1).unwrap();
        runtime.focus(other);
        runtime.new_tab("/bin/sh", &[]).unwrap();
        runtime.select_tab(1).unwrap();
        assert!(runtime.move_focused_to_tab(2).unwrap());
        assert_eq!(runtime.zoomed_pane(), None);
    }

    #[test]
    fn move_tab_at_boundary_is_noop_and_keeps_zoom() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        runtime.new_tab("/bin/sh", &[]).unwrap();
        runtime.select_tab(0).unwrap();
        assert!(runtime.toggle_zoom().unwrap());
        assert!(!runtime.move_active_tab(-1).unwrap());
        assert!(runtime.zoomed_pane().is_some());
        runtime.select_tab(1).unwrap();
        assert!(!runtime.move_active_tab(1).unwrap());
    }

    #[test]
    fn placeholder_pane_is_a_strip_handle() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let first = runtime.focused_id();
        let second = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        runtime.mark_attach_session(second, "2".into(), "seat".into());
        runtime.panes.get_mut(&second).unwrap().child_alive = false;
        assert!(runtime.drain_all().0);
        assert!(runtime.is_placeholder(second));
        runtime
            .set_geom(HostGeom {
                cell_w: 10,
                cell_h: 16,
                window_pad: 0,
                slack_x: 0,
                slack_y: 0,
                pane_gap: 0,
                rail_gap: 0,
                inner_pad: 0,
                top_chrome_px: 16,
                pane_header_px: 0,
                scrollbar_gutter_px: 0,
                rail_side: RailSide::Off,
                rail_px: 0,
                rail_chip_cols: 0,
                sidebar_px: 0,
                chrome: ChromeGeom::CLASSIC,
            })
            .unwrap();
        assert_eq!(
            runtime.tab_strip_hit(15, 4, 200, true),
            Some(StripHit::Pane {
                tab: 0,
                pane: second,
                handle: 1,
            })
        );
        let _ = first;
    }

    #[test]
    fn unseen_badge_accumulates_on_inactive_tab() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let first_pane = runtime.focused_id();
        runtime.new_tab("/bin/sh", &[]).unwrap();
        runtime.panes.get_mut(&first_pane).unwrap().last_output_at =
            Some(Instant::now() - QUIET_GAP - Duration::from_millis(20));
        runtime
            .panes
            .get(&first_pane)
            .unwrap()
            .send_bytes(b"printf 'INACTIVE_TAB\\n'\n".to_vec())
            .unwrap();
        drain_until(&mut runtime, "INACTIVE_TAB");
        assert!(runtime.pane_unseen(first_pane));
        runtime.select_tab(0).unwrap();
        assert!(!runtime.pane_unseen(first_pane));
    }

    #[test]
    fn flag_off_emulator_does_not_collect_apc() {
        let runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        assert!(!runtime.focused().emulator.collects_apc());
    }

    #[test]
    fn flag_on_emulator_collects_apc() {
        #[cfg(native_transport)]
        let _clock = crate::native::service::PausedClockScope::enter();
        let mut runtime = MuxRuntime::spawn_experimental("/bin/sh", &[], 80, 24).unwrap();
        assert!(runtime.focused().emulator.collects_apc());
        let second = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        assert!(runtime.panes[&second].emulator.collects_apc());
    }

    #[test]
    fn tab_slot_bounds_align_with_window_pad() {
        let stride = 200;
        for window_pad in [0usize, 5] {
            let pad = effective_tab_end_pad(window_pad, stride);
            assert_eq!(pad, window_pad, "pad={window_pad}");
            let (origin, _) = tab_content_origin_and_slot(stride, 2, window_pad, 0).unwrap();
            assert_eq!(origin, window_pad);
            let (x0, w0) = tab_slot_bounds(0, 2, stride, window_pad, 0).unwrap();
            let (x1, w1) = tab_slot_bounds(1, 2, stride, window_pad, 0).unwrap();
            assert_eq!(x0, window_pad);
            assert_eq!(x1 + w1, stride - window_pad);
            assert!(x0 + w0 <= x1);
            let close1 = tab_close_left(x1, w1, 8).unwrap();
            assert!(
                close1 + 8 + TAB_CLOSE_INSET <= stride - window_pad,
                "last close must sit inside end pad={window_pad}"
            );
            assert!(tab_close_left(0, 8, 8).is_none());
            assert_eq!(tab_close_left(10, 8 + TAB_CLOSE_INSET, 8), Some(10));
        }
        let (origin, _) = tab_content_origin_and_slot(stride, 2, 40, 0).unwrap();
        assert_eq!(origin, 40);
        let (x1, w1) = tab_slot_bounds(1, 2, stride, 40, 0).unwrap();
        assert_eq!(x1 + w1, stride - 40);
    }

    #[test]
    fn tab_gaps_are_chrome_wide_and_dead_to_hits() {
        let stride = 200;
        let pad = 5;
        let gap = 6;
        let (x0, w0) = tab_slot_bounds(0, 2, stride, pad, gap).unwrap();
        let (x1, w1) = tab_slot_bounds(1, 2, stride, pad, gap).unwrap();
        assert_eq!(x0, pad);
        assert_eq!(x1 + w1, stride - pad);
        assert_eq!(x1, x0 + w0 + gap);
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        runtime.new_tab("/bin/sh", &[]).unwrap();
        runtime
            .set_geom(HostGeom {
                cell_w: 8,
                cell_h: 16,
                window_pad: pad,
                slack_x: 0,
                slack_y: 0,
                pane_gap: gap,
                rail_gap: gap,
                inner_pad: 0,
                top_chrome_px: 16,
                pane_header_px: 0,
                scrollbar_gutter_px: 0,
                rail_side: RailSide::Off,
                rail_px: 0,
                rail_chip_cols: 0,
                sidebar_px: 0,
                chrome: ChromeGeom::CLASSIC,
            })
            .unwrap();
        assert_eq!(runtime.tab_index_at_px(x0, 4, stride), Some(0));
        assert_eq!(runtime.tab_index_at_px(x1, 4, stride), Some(1));
        for px in x0 + w0..x1 {
            assert_eq!(
                runtime.tab_index_at_px(px, 4, stride),
                None,
                "gap pixel {px} must be dead"
            );
        }
    }

    #[test]
    fn rail_slots_ignore_active_tab_pane_count() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        runtime.new_tab("/bin/sh", &[]).unwrap();
        assert!(runtime.select_tab(0).unwrap());
        let configured = 5usize;
        let stride = 200;
        let pad = 5;
        let split = HostGeom {
            cell_w: 8,
            cell_h: 16,
            window_pad: pad,
            slack_x: 0,
            slack_y: 0,
            pane_gap: 5,
            rail_gap: configured,
            inner_pad: 0,
            top_chrome_px: 16,
            pane_header_px: 0,
            scrollbar_gutter_px: 0,
            rail_side: RailSide::Off,
            rail_px: 0,
            rail_chip_cols: 0,
            sidebar_px: 0,
            chrome: ChromeGeom::CLASSIC,
        };
        runtime.set_geom(split).unwrap();
        assert_eq!(runtime.active_pane_count(), 2);
        let before: Vec<_> = (0..2)
            .map(|i| tab_slot_bounds(i, 2, stride, pad, runtime.geom().rail_gap).unwrap())
            .collect();
        assert_eq!(
            before,
            [
                tab_slot_bounds(0, 2, stride, pad, configured).unwrap(),
                tab_slot_bounds(1, 2, stride, pad, configured).unwrap()
            ]
        );

        assert!(runtime.select_tab(1).unwrap());
        let single = HostGeom {
            pane_gap: 0,
            rail_gap: configured,
            ..split
        };
        runtime.set_geom(single).unwrap();
        assert_eq!(runtime.active_pane_count(), 1);
        assert_eq!(runtime.geom().pane_gap, 0);
        assert_eq!(runtime.geom().rail_gap, configured);
        let after: Vec<_> = (0..2)
            .map(|i| tab_slot_bounds(i, 2, stride, pad, runtime.geom().rail_gap).unwrap())
            .collect();
        assert_eq!(
            after, before,
            "rail slots must not move when pane_gap drops"
        );
        let collapsed: Vec<_> = (0..2)
            .map(|i| tab_slot_bounds(i, 2, stride, pad, runtime.geom().pane_gap).unwrap())
            .collect();
        assert_ne!(
            collapsed, before,
            "using pane_gap would still collapse the rail"
        );
        assert_eq!(runtime.tab_index_at_px(before[0].0, 4, stride), Some(0));
        assert_eq!(runtime.tab_index_at_px(before[1].0, 4, stride), Some(1));
    }

    #[test]
    fn tab_badge_center_matches_close_centerline() {
        for bar_h in [12usize, 16, 17, 24] {
            let badge_center = tab_badge_top(bar_h) + TAB_BADGE_SIZE / 2;
            assert_eq!(badge_center, tab_chrome_center_y(bar_h), "bar_h={bar_h}");
        }
    }

    #[test]
    fn tab_index_at_px_maps_strip_and_ignores_content() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        runtime.new_tab("/bin/sh", &[]).unwrap();
        let geom = HostGeom {
            cell_w: 8,
            cell_h: 16,
            window_pad: 0,
            slack_x: 0,
            slack_y: 0,
            pane_gap: 0,
            rail_gap: 0,
            inner_pad: 0,
            top_chrome_px: 16,
            pane_header_px: 0,
            scrollbar_gutter_px: 0,
            rail_side: RailSide::Off,
            rail_px: 0,
            rail_chip_cols: 0,
            sidebar_px: 0,
            chrome: ChromeGeom::CLASSIC,
        };
        runtime.set_geom(geom).unwrap();
        let stride = 160;
        assert_eq!(runtime.tab_index_at_px(0, 4, stride), Some(0));
        assert_eq!(runtime.tab_index_at_px(90, 4, stride), Some(1));
        assert_eq!(runtime.tab_index_at_px(stride - 1, 4, stride), Some(1));
        assert_eq!(runtime.tab_index_at_px(10, 20, stride), None);

        let padded = HostGeom {
            window_pad: 40,
            slack_x: 0,
            slack_y: 0,
            ..geom
        };
        runtime.set_geom(padded).unwrap();
        assert_eq!(runtime.tab_index_at_px(10, 4, stride), None);
        assert_eq!(runtime.tab_index_at_px(45, 4, stride), Some(0));
        assert_eq!(runtime.tab_index_at_px(100, 4, stride), Some(1));
        assert_eq!(runtime.tab_index_at_px(155, 4, stride), None);
        assert_eq!(runtime.tab_hit_at_px(45, 4, stride), Some((0, false)));
        assert_eq!(runtime.tab_hit_at_px(79, 4, stride), Some((0, true)));
        let (x1, w1) = tab_slot_bounds(1, 2, stride, 40, 0).unwrap();
        let close1 = tab_close_left(x1, w1, 8).unwrap();
        assert_eq!(runtime.tab_hit_at_px(close1, 4, stride), Some((1, true)));
        assert!(close1 + 8 <= stride - 40);
        runtime.set_geom(geom).unwrap();
        assert_eq!(runtime.tab_hit_at_px(0, 4, stride), Some((0, false)));
        assert_eq!(runtime.tab_hit_at_px(75, 4, stride), Some((0, true)));
        runtime.select_tab(1).unwrap();
        assert!(runtime.tab_infos()[1].selected);
        runtime
            .rename_window(runtime.window_at_tab(1).unwrap(), "notes")
            .unwrap();
        assert_eq!(runtime.tab_infos()[1].title, "notes");
    }

    #[test]
    fn tab_strip_hit_selects_empty_handle_row_and_distinguishes_pane_handle() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let pane = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        runtime
            .set_geom(HostGeom {
                cell_w: 8,
                cell_h: 16,
                window_pad: 0,
                slack_x: 0,
                slack_y: 0,
                pane_gap: 0,
                rail_gap: 0,
                inner_pad: 0,
                top_chrome_px: 32,
                pane_header_px: 0,
                scrollbar_gutter_px: 0,
                rail_side: RailSide::Off,
                rail_px: 0,
                rail_chip_cols: 0,
                sidebar_px: 0,
                chrome: ChromeGeom::CLASSIC,
            })
            .unwrap();

        assert_eq!(
            runtime.tab_strip_hit(24, 20, 160, false),
            Some(StripHit::Tab {
                index: 0,
                close: false
            })
        );
        assert_eq!(
            runtime.tab_strip_hit(12, 20, 160, false),
            Some(StripHit::Pane {
                tab: 0,
                pane,
                handle: 1,
            })
        );
    }

    #[test]
    fn detach_view_closes_extra_tab_then_asks_host_exit() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        runtime.new_tab("/bin/sh", &[]).unwrap();
        assert_eq!(runtime.tab_count(), 2);
        assert_eq!(runtime.detach_view().unwrap(), DetachView::ClosedTab);
        assert_eq!(runtime.tab_count(), 1);
        assert!(!runtime.all_children_exited());
        assert_eq!(runtime.detach_view().unwrap(), DetachView::ExitHost);
        assert_eq!(runtime.tab_count(), 1);
        assert!(!runtime.all_children_exited());
    }

    #[test]
    fn close_tab_at_closes_without_requiring_select() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        runtime.new_tab("/bin/sh", &[]).unwrap();
        runtime.new_tab("/bin/sh", &[]).unwrap();
        assert_eq!(runtime.tab_count(), 3);
        runtime.select_tab(0).unwrap();
        assert!(runtime.close_tab_at(2).unwrap());
        assert_eq!(runtime.tab_count(), 2);
        assert!(runtime.tab_infos()[0].selected);
        assert!(runtime.close_tab_at(0).unwrap());
        assert_eq!(runtime.tab_count(), 1);
        assert!(!runtime.close_tab_at(0).unwrap());
    }

    #[test]
    fn only_pane_exit_closes_tab_and_selects_neighbor() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        runtime.new_tab("/bin/sh", &[]).unwrap();
        runtime.new_tab("/bin/sh", &[]).unwrap();
        runtime.select_tab(1).unwrap();
        let mid = runtime.focused_id();
        runtime.panes.get_mut(&mid).unwrap().child_alive = false;
        assert!(runtime.drain_all().0);
        assert_eq!(runtime.tab_count(), 2);
        assert!(runtime.tab_infos()[0].selected);
        assert!(!runtime.all_children_exited());
        assert_eq!(runtime.rects.len(), 1);
        assert_eq!(runtime.rects[0].1.cols, 80);
        assert_eq!(
            runtime.pane_at_cell(3, 4),
            Some((runtime.focused_id(), 4, 3))
        );
    }

    #[test]
    fn last_pane_of_last_tab_exit_leaves_host_teardown_signal() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let only = runtime.focused_id();
        runtime.panes.get_mut(&only).unwrap().child_alive = false;
        let _ = runtime.drain_all();
        assert_eq!(runtime.tab_count(), 1);
        assert_eq!(runtime.panes.len(), 1);
        assert!(runtime.all_children_exited());
        assert!(!runtime.close_tab().unwrap());
    }

    #[test]
    fn unfocused_only_pane_exit_does_not_steal_focus() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let first_pane = runtime.focused_id();
        let first_tab = runtime.active_window_id();
        let second_tab = runtime.new_tab("/bin/sh", &[]).unwrap();
        runtime.panes.get_mut(&first_pane).unwrap().child_alive = false;
        let _ = runtime.drain_all();
        assert_eq!(runtime.tab_count(), 1);
        assert_eq!(runtime.active_window_id(), second_tab);
        assert_ne!(runtime.active_window_id(), first_tab);
        assert!(!runtime.panes.contains_key(&first_pane));
        assert_eq!(runtime.rects.len(), 1);
        assert_eq!(runtime.rects[0].1.cols, 80);
        assert_eq!(
            runtime.pane_at_cell(3, 4),
            Some((runtime.focused_id(), 4, 3))
        );
        assert!(!runtime.all_children_exited());
    }

    #[test]
    fn unfocused_nonfinal_pane_exit_does_not_steal_focus() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let first = runtime.focused_id();
        let second = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        let second_tab = runtime.new_tab("/bin/sh", &[]).unwrap();
        runtime.panes.get_mut(&second).unwrap().child_alive = false;
        let _ = runtime.drain_all();
        assert_eq!(runtime.tab_count(), 2);
        assert_eq!(runtime.active_window_id(), second_tab);
        assert!(runtime.panes.contains_key(&first));
        assert!(!runtime.panes.contains_key(&second));
        assert_eq!(runtime.rects.len(), 1);
        assert_eq!(runtime.rects[0].0, runtime.focused_id());
        assert_ne!(runtime.focused_id(), first);
    }

    #[cfg(unix)]
    #[test]
    fn real_child_exit_wakes_and_closes_only_pane_tab() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let woke = Arc::new(AtomicBool::new(false));
        let flag = woke.clone();
        let wake: Wake = Arc::new(move || {
            flag.store(true, Ordering::Relaxed);
        });
        let mut runtime = MuxRuntime::spawn_with_wake("/bin/sh", &[], 80, 24, wake).unwrap();
        runtime.new_tab("/bin/sh", &[]).unwrap();
        assert_eq!(runtime.tab_count(), 2);
        runtime.focused().send_bytes(b"exit\n".to_vec()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            let _ = runtime.drain_all();
            if runtime.tab_count() == 1 && woke.load(Ordering::Relaxed) {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            woke.load(Ordering::Relaxed),
            "child exit must proxy-wake the event loop"
        );
        assert_eq!(runtime.tab_count(), 1);
        assert!(!runtime.all_children_exited());
    }

    #[test]
    fn dividers_follow_the_split_tree_and_resize_moves_the_boundary() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let first = runtime.focused_id();
        let second = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        runtime
            .set_geom(HostGeom {
                cell_w: 10,
                cell_h: 16,
                window_pad: 0,
                slack_x: 0,
                slack_y: 0,
                pane_gap: 4,
                rail_gap: 4,
                inner_pad: 0,
                top_chrome_px: 0,
                pane_header_px: 0,
                scrollbar_gutter_px: 0,
                rail_side: RailSide::Off,
                rail_px: 0,
                rail_chip_cols: 0,
                sidebar_px: 0,
                chrome: ChromeGeom::CLASSIC,
            })
            .unwrap();
        let dividers = runtime.dividers();
        assert_eq!(dividers.len(), 1);
        let divider = &dividers[0];
        assert_eq!(divider.axis, Axis::Horizontal);
        assert!(divider.path.is_empty(), "root split");
        assert_eq!(divider.bounds.cols, 80);
        assert_eq!(divider.boundary, 40, "second half starts mid-window");
        // The divider band is the gap (plus slop) at the boundary.
        let geom = runtime.geom();
        // Slots carry half the gap on each side: the first ends at 398, the
        // second starts at 402, so the band is 398..402 widened by the slop.
        let (x, _, w, _) = geom.divider_px(divider, 3);
        assert_eq!((x, w), (398 - 3, 4 + 6));
        assert!(runtime.divider_at(40 * 10 - 2, 100, 3).is_some());
        assert!(runtime.divider_at(200, 100, 3).is_none());
        assert_eq!(geom.divider_ratio_at(divider, 200, 0), 0.25);
        // Resize to 25 % and the boundary follows; both panes still exist.
        assert!(runtime.resize_split(&[], 0.25).unwrap());
        let moved = runtime.dividers();
        assert_eq!(moved[0].boundary, 20);
        let rects: HashMap<PaneId, CellRect> = runtime.rects().collect();
        assert_eq!(rects[&first].cols, 20);
        assert_eq!(rects[&second].col, 20);
        // Below the minimum: the geometry clamps the first pane to its
        // minimum width instead of collapsing it.
        assert!(runtime.resize_split(&[], 0.001).unwrap());
        let clamped = runtime.dividers()[0].boundary;
        assert!(
            (DEFAULT_MIN_COLS..20).contains(&clamped),
            "boundary {clamped} must sit at the minimum"
        );
        let rects: HashMap<PaneId, CellRect> = runtime.rects().collect();
        assert!(rects[&first].cols >= DEFAULT_MIN_COLS);
        // A path into a leaf is not a split.
        assert!(!runtime.resize_split(&[true], 0.5).unwrap());
        // Nested split: the child divider carries its path.
        runtime
            .split_focused("/bin/sh", &[], Axis::Vertical, 0.5)
            .unwrap();
        let nested = runtime.dividers();
        assert_eq!(nested.len(), 2);
        assert_eq!(nested[1].axis, Axis::Vertical);
        assert_eq!(nested[1].path.len(), 1);
        // Zoomed: no dividers.
        runtime.toggle_zoom().unwrap();
        assert!(runtime.dividers().is_empty());
    }

    #[test]
    fn swap_and_rotate_move_panes_and_keep_focus_on_the_pane() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let a = runtime.focused_id();
        assert!(!runtime.swap_focused(1).unwrap(), "single pane");
        assert!(!runtime.rotate_panes(1).unwrap());
        let b = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        let c = runtime
            .split_focused("/bin/sh", &[], Axis::Vertical, 0.5)
            .unwrap();
        let order = |r: &MuxRuntime| r.domain.window(r.active_window()).unwrap().layout.panes();
        assert_eq!(order(&runtime), vec![a, b, c]);
        assert_eq!(runtime.focused_id(), c);
        // Swap c with its previous neighbour b: order a c b, focus still c.
        assert!(runtime.swap_focused(-1).unwrap());
        assert_eq!(order(&runtime), vec![a, c, b]);
        assert_eq!(runtime.focused_id(), c);
        // Rotate forward: last leaf moves to the first slot.
        assert!(runtime.rotate_panes(1).unwrap());
        assert_eq!(order(&runtime), vec![b, a, c]);
        assert_eq!(runtime.focused_id(), c);
        // Rects follow the new order: the pane in slot 0 owns the left column.
        let rects: HashMap<PaneId, CellRect> = runtime.rects().collect();
        assert_eq!(rects[&b].col, 0);
        assert!(rects[&a].col > 0);
        // Zoomed swap leaves zoom first and still works.
        runtime.toggle_zoom().unwrap();
        assert!(runtime.swap_focused(1).unwrap());
        assert!(runtime.zoomed_pane().is_none());
    }

    #[test]
    fn swap_panes_exchanges_two_panes_in_the_same_window() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let a = runtime.focused_id();
        let b = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        let c = runtime
            .split_focused("/bin/sh", &[], Axis::Vertical, 0.5)
            .unwrap();
        let order = |r: &MuxRuntime| r.domain.window(r.active_window()).unwrap().layout.panes();
        assert_eq!(order(&runtime), vec![a, b, c]);
        // A pane dropped on another pane's handle swaps with it; focus stays.
        runtime.focus(b);
        assert!(runtime.swap_panes(a, c).unwrap());
        assert_eq!(order(&runtime), vec![c, b, a]);
        assert_eq!(runtime.focused_id(), b);
        assert!(!runtime.swap_panes(a, a).unwrap(), "same pane is a no-op");
    }

    #[test]
    fn a_floating_pane_owns_a_point_on_the_divider_under_it() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let _top = runtime.focused_id();
        let bottom = runtime
            .split_focused("/bin/sh", &[], Axis::Vertical, 0.5)
            .unwrap();
        assert!(runtime.focus(bottom));
        let corner = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        let overlay = CellRect {
            col: 0,
            row: 6,
            cols: 50,
            rows: 14,
        };
        assert!(runtime.float_pane(corner, overlay).unwrap());
        let geom = HostGeom {
            cell_w: 10,
            cell_h: 20,
            window_pad: 0,
            slack_x: 0,
            slack_y: 0,
            pane_gap: 4,
            rail_gap: 0,
            inner_pad: 0,
            top_chrome_px: 0,
            pane_header_px: 0,
            scrollbar_gutter_px: 0,
            rail_side: RailSide::Off,
            rail_px: 0,
            rail_chip_cols: 0,
            sidebar_px: 0,
            chrome: ChromeGeom::CLASSIC,
        };
        runtime.set_geom(geom).unwrap();
        assert!(
            !runtime.dividers().is_empty(),
            "hiding one pane of three leaves a split"
        );
        let float_rect = runtime
            .rects()
            .find(|(pane, _)| *pane == corner)
            .map(|(_, rect)| rect)
            .expect("the overlay is laid out");
        let (fx, fy, fw, fh) = geom.pane_slot_px(float_rect);
        let inside = (fx + fw / 2, fy + fh / 2);
        assert_eq!(runtime.pane_at_px(inside.0, inside.1), Some(corner));
        assert!(runtime.float_owns_px(inside.0, inside.1));
        let divider = runtime
            .dividers()
            .into_iter()
            .find(|divider| {
                let (x, y, w, h) = geom.divider_px(divider, 3);
                let sx = x + w / 2;
                let sy = y + h / 2;
                sx >= fx && sx < fx + fw && sy >= fy && sy < fy + fh
            })
            .expect("the overlay covers a tiled divider");
        let (x, y, w, h) = geom.divider_px(&divider, 3);
        let (sx, sy) = (x + w / 2, y + h / 2);
        assert_eq!(
            runtime.divider_at(sx, sy, 3),
            None,
            "a click on the floating pane must not grab the divider under it"
        );
        assert_eq!(runtime.pane_at_px(sx, sy), Some(corner));
        assert_eq!(
            runtime.pane_at_cell(float_rect.col + 1, float_rect.row + 1),
            Some((corner, 1, 1))
        );
    }

    #[test]
    fn pane_at_px_finds_the_pane_whose_slot_holds_the_pointer() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let a = runtime.focused_id();
        let b = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        let geom = HostGeom {
            cell_w: 10,
            cell_h: 20,
            window_pad: 5,
            slack_x: 0,
            slack_y: 0,
            pane_gap: 5,
            rail_gap: 5,
            inner_pad: 5,
            top_chrome_px: 0,
            pane_header_px: 0,
            scrollbar_gutter_px: 8,
            rail_side: RailSide::Off,
            rail_px: 0,
            rail_chip_cols: 0,
            sidebar_px: 0,
            chrome: ChromeGeom::CLASSIC,
        };
        runtime.set_geom(geom).unwrap();
        let rects: HashMap<PaneId, CellRect> = runtime.rects().collect();
        let centre = |pane| {
            let (x, y, w, h) = geom.pane_slot_px(rects[&pane]);
            (x + w / 2, y + h / 2)
        };
        let (ax, ay) = centre(a);
        let (bx, by) = centre(b);
        assert_eq!(runtime.pane_at_px(ax, ay), Some(a));
        assert_eq!(runtime.pane_at_px(bx, by), Some(b));
        assert_eq!(runtime.pane_at_px(0, 0), None, "outside every slot");
    }

    #[test]
    fn pane_drag_press_then_release_swaps_the_two_panes_in_order() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let a = runtime.focused_id();
        let b = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        let geom = HostGeom {
            cell_w: 10,
            cell_h: 20,
            window_pad: 5,
            slack_x: 0,
            slack_y: 0,
            pane_gap: 5,
            rail_gap: 5,
            inner_pad: 5,
            top_chrome_px: 0,
            pane_header_px: 0,
            scrollbar_gutter_px: 8,
            rail_side: RailSide::Off,
            rail_px: 0,
            rail_chip_cols: 0,
            sidebar_px: 0,
            chrome: ChromeGeom::CLASSIC,
        };
        runtime.set_geom(geom).unwrap();
        let slot_of = |runtime: &MuxRuntime, pane| {
            let rect: HashMap<PaneId, CellRect> = runtime.rects().collect();
            let (x, y, w, h) = geom.pane_slot_px(rect[&pane]);
            (x + w / 2, y + h / 2)
        };
        let order_before = runtime.rects().collect::<HashMap<_, _>>();
        // Press on a's slot, release on b's slot: the drop is the same-tab
        // pane under the pointer, so the drop resolves to b and swaps.
        let press = slot_of(&runtime, a);
        let release = slot_of(&runtime, b);
        assert_eq!(runtime.pane_at_px(press.0, press.1), Some(a));
        assert_eq!(runtime.pane_at_px(release.0, release.1), Some(b));
        let target = runtime
            .pane_at_px(release.0, release.1)
            .filter(|target| *target != a)
            .expect("release lands on another pane");
        assert!(runtime.swap_panes(a, target).unwrap());
        let order_after = runtime.rects().collect::<HashMap<_, _>>();
        assert_eq!(order_after[&a], order_before[&b], "a takes b's slot");
        assert_eq!(order_after[&b], order_before[&a], "b takes a's slot");
    }

    #[test]
    fn pane_drag_handle_release_on_another_pane_swaps_in_the_same_tab() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let a = runtime.focused_id();
        let b = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        // Strip-handle release: the hit names pane b in tab 0, so the drop
        // target is b and only the same-tab swap applies.
        let hit = Some(StripHit::Pane {
            tab: 0,
            pane: b,
            handle: 0,
        });
        let target = pane_drop_swap_target(0, a, hit).expect("same-tab drop");
        assert_eq!(target, b);
        let before = runtime.rects().collect::<HashMap<_, _>>();
        assert!(runtime.swap_panes(a, target).unwrap());
        let after = runtime.rects().collect::<HashMap<_, _>>();
        assert_eq!(after[&a], before[&b]);
        assert_eq!(after[&b], before[&a]);
    }

    #[test]
    fn pane_drop_swaps_only_with_another_pane_in_the_same_tab() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let pane = runtime.focused_id();
        let other = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        let handle = |tab, pane| {
            Some(StripHit::Pane {
                tab,
                pane,
                handle: 0,
            })
        };
        assert_eq!(
            pane_drop_swap_target(0, pane, handle(0, other)),
            Some(other)
        );
        assert_eq!(pane_drop_swap_target(0, pane, handle(0, pane)), None);
        assert_eq!(pane_drop_swap_target(0, pane, handle(1, other)), None);
        assert_eq!(
            pane_drop_swap_target(0, pane, Some(StripHit::EmptyEnd)),
            None
        );
        assert_eq!(pane_drop_swap_target(0, pane, None), None);
    }

    #[test]
    fn last_pane_and_last_tab_jump_back_and_forget_closed_targets() {
        let mut runtime = MuxRuntime::spawn("/bin/sh", &[], 80, 24).unwrap();
        let first = runtime.focused_id();
        assert!(!runtime.focus_last_pane(), "nothing to go back to");
        let second = runtime
            .split_focused("/bin/sh", &[], Axis::Horizontal, 0.5)
            .unwrap();
        assert_eq!(runtime.focused_id(), second);
        assert!(runtime.focus_last_pane());
        assert_eq!(runtime.focused_id(), first);
        assert!(runtime.focus_last_pane(), "toggles back");
        assert_eq!(runtime.focused_id(), second);
        // Tabs: new tab, then last-tab returns, then again forwards.
        runtime.new_tab("/bin/sh", &[]).unwrap();
        assert_eq!(runtime.selected_tab_index(), 1);
        assert!(runtime.select_last_tab().unwrap());
        assert_eq!(runtime.selected_tab_index(), 0);
        assert!(runtime.select_last_tab().unwrap());
        assert_eq!(runtime.selected_tab_index(), 1);
        // Move the focused pane of tab 1 into tab 0: the view lands on tab 0,
        // last-tab points back at tab 1, and the displaced pane of tab 0 is
        // that tab's last pane.
        let tab1_pane = runtime.focused_id();
        assert!(runtime.move_focused_to_tab(0).unwrap());
        assert_eq!(runtime.selected_tab_index(), 0);
        assert_eq!(runtime.focused_id(), tab1_pane);
        assert!(runtime.focus_last_pane(), "displaced pane is the last pane");
        assert_ne!(runtime.focused_id(), tab1_pane);
        // Tab 1 is now empty and gone, so last-tab has nothing to return to.
        assert_eq!(runtime.tab_count(), 1);
        assert!(!runtime.select_last_tab().unwrap());
        assert_eq!(runtime.selected_tab_index(), 0);
    }
}
