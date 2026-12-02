// SPDX-License-Identifier: MIT
//! Tab overview: every tab as a live preview, picked from the keyboard.
//!
//! Previews read the emulators the host already keeps for every pane, so
//! opening the overview starts no client, attaches nothing and resizes no
//! pane: nothing under it reflows. Each card draws its tab as a cell minimap
//! (one block per cell, coloured by the cell); the selected card is a true
//! render of the tab, scaled down. Tabs in the Space in front and in parked
//! Space views have live previews. Other Spaces have no live view in this
//! window, so they get a name card that opens the Space.

use super::*;
use crate::graphite::{Face, Rect};
use prismattyc_mux::{CellRect, WindowId};
use std::collections::HashMap;

/// What a card opens.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Target {
    /// A tab of a live Space view: the one in front or a parked one.
    Tab {
        owner: Option<String>,
        window: WindowId,
    },
    /// A Space with no live view in this window.
    Space { name: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Card {
    pub title: String,
    /// Pane count and Space, shown under the title.
    pub detail: String,
    /// Mail, unseen output and attention, for the accessibility tree.
    pub description: String,
    /// Pane names, read out for the selected card.
    pub panes: Vec<String>,
    pub target: Target,
    /// The tab in front when the overview opened.
    pub current: bool,
}

impl Card {
    fn matches(&self, filter: &str) -> bool {
        let filter = filter.to_lowercase();
        filter.is_empty()
            || self.title.to_lowercase().contains(&filter)
            || self.detail.to_lowercase().contains(&filter)
    }

    /// One accessibility row: what the card is, then its state and panes.
    pub(super) fn reader_row(&self) -> String {
        let mut row = format!("{}, {}", self.title, self.detail);
        if self.current {
            row.push_str(", current tab");
        }
        if !self.description.is_empty() {
            row.push_str(", ");
            row.push_str(&self.description);
        }
        if self.panes.len() > 1 {
            row.push_str(". Panes: ");
            row.push_str(&self.panes.join(", "));
        }
        row
    }
}

/// A selected card's true render, kept until its tab changes.
struct TrueRender {
    key: (Target, usize, usize, u64),
    inputs: RenderInputs,
    pixels: Vec<u32>,
}

/// Everything besides the tab's content that a true render depends on. A
/// theme reload, an appearance change or a font change repaints the
/// overview; the cached render is reused only while all of these hold.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct RenderInputs {
    theme: theme::Theme,
    /// The configured font file and fallback files: a reload can swap in
    /// another face with the same name and metrics.
    font_path: Option<std::path::PathBuf>,
    font_fallback: Vec<std::path::PathBuf>,
    font: String,
    font_px: u32,
    cell: (usize, usize),
    /// Fallback glyphs still loading: when one lands, render again.
    pending_glyphs: usize,
    ligatures: bool,
    features: Vec<String>,
}

impl RenderInputs {
    pub(super) fn of(host: &HostState) -> Self {
        Self {
            theme: host.theme.clone(),
            font_path: host.font_path.clone(),
            font_fallback: host.font_fallback.clone(),
            font: host.font.primary_name().to_string(),
            font_px: host.font.px.to_bits(),
            cell: (host.font.cell_w, host.font.cell_h),
            pending_glyphs: host.font.pending_fallback_count(),
            ligatures: host.font_ligatures,
            features: host.font_features.clone(),
        }
    }
}

impl TrueRender {
    fn fits(&self, key: &(Target, usize, usize, u64), inputs: &RenderInputs) -> bool {
        self.key == *key && self.inputs == *inputs
    }
}

/// Cards refresh at most this often while the overview is open. Pane output
/// under it never repaints the window by itself.
pub(super) const LIVE_INTERVAL: Duration = Duration::from_millis(100);
/// The selected card's true render, the costly one, refreshes at most this
/// often while its tab keeps changing.
pub(super) const TRUE_RENDER_INTERVAL: Duration = Duration::from_millis(250);

/// What changed pane content under the open overview asks for.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Refresh {
    /// Nothing to show, or reduced motion holds the snapshot.
    Idle,
    /// Repaint now.
    Now,
    /// Repaint at this time, one interval after the last refresh.
    At(Instant),
}

pub(super) fn refresh(
    changed: bool,
    reduced: bool,
    last: Option<Instant>,
    now: Instant,
) -> Refresh {
    if !changed || reduced {
        return Refresh::Idle;
    }
    match last.map(|at| at + LIVE_INTERVAL) {
        Some(due) if due > now => Refresh::At(due),
        _ => Refresh::Now,
    }
}

/// A card's minimap as last drawn.
struct CardCache {
    key: (usize, usize, u64),
    inputs: RenderInputs,
    pixels: Vec<u32>,
}

pub(super) struct Overview {
    cards: Vec<Card>,
    /// Index into `cards`.
    selected: usize,
    filter: String,
    /// Columns and first row shown, from the last paint.
    columns: usize,
    first_row: usize,
    hits: Vec<(usize, Rect)>,
    true_render: Option<TrueRender>,
    /// True renders made since the overview opened, for render status.
    true_renders: u64,
    /// When the last true render was made, for its own refresh interval.
    last_true_at: Option<Instant>,
    /// A true render held back by its interval, due at this time.
    true_due: Option<Instant>,
    minimaps: HashMap<Target, CardCache>,
    minimap_renders: u64,
    /// Renders per card (minimap or true), for render status.
    renders: HashMap<Target, u64>,
    /// Reduced motion (the setting or the system's), read at open: cards are
    /// a snapshot, taken again only when the selection changes.
    reduced: bool,
    /// The selection the snapshot was taken for.
    snapshot_selected: usize,
    /// Pane content the cards last refreshed for.
    seen: u64,
    last_refresh: Option<Instant>,
    /// A refresh held back by the interval, due at this time.
    due: Option<Instant>,
    refreshes: u64,
    /// Parked view names, read at open.
    names: ViewNames,
    /// Card text (titles, pane names, mail, unseen, attention, tabs opened
    /// or closed) is rebuilt at most once an interval after output.
    text_checked: Option<Instant>,
    text_due: Option<Instant>,
    text_refreshes: u64,
}

impl Overview {
    #[cfg(test)]
    pub(super) fn new(cards: Vec<Card>) -> Self {
        Self::live(cards, false, 0)
    }

    /// An overview over `cards`; `reduced` holds snapshot cards, `seen` is
    /// the pane content they open with.
    pub(super) fn live(cards: Vec<Card>, reduced: bool, seen: u64) -> Self {
        let selected = cards.iter().position(|card| card.current).unwrap_or(0);
        Self {
            cards,
            selected,
            filter: String::new(),
            columns: 1,
            first_row: 0,
            hits: Vec::new(),
            true_render: None,
            true_renders: 0,
            last_true_at: None,
            true_due: None,
            minimaps: HashMap::new(),
            minimap_renders: 0,
            renders: HashMap::new(),
            reduced,
            snapshot_selected: selected,
            seen,
            last_refresh: None,
            due: None,
            refreshes: 0,
            names: ViewNames::new(),
            text_checked: None,
            text_due: None,
            text_refreshes: 0,
        }
    }

    /// Take freshly built cards. The selection stays on the same card when it
    /// is still there; previews of cards that are gone are dropped. Returns
    /// whether anything a person sees changed.
    pub(super) fn replace_cards(&mut self, cards: Vec<Card>) -> bool {
        if cards == self.cards {
            return false;
        }
        let target = self
            .cards
            .get(self.selected)
            .map(|card| card.target.clone());
        let kept = target
            .as_ref()
            .and_then(|target| cards.iter().position(|card| &card.target == target));
        let snapshot_kept = kept.is_some() && self.snapshot_selected == self.selected;
        self.selected = kept.unwrap_or_else(|| self.selected.min(cards.len().saturating_sub(1)));
        if snapshot_kept {
            self.snapshot_selected = self.selected;
        }
        self.cards = cards;
        if self.position().is_none() {
            self.select_visible(0);
        }
        let targets: Vec<Target> = self.cards.iter().map(|card| card.target.clone()).collect();
        self.minimaps.retain(|target, _| targets.contains(target));
        true
    }

    /// Cards that match the filter, as indexes into `cards`.
    fn visible(&self) -> Vec<usize> {
        (0..self.cards.len())
            .filter(|index| self.cards[*index].matches(&self.filter))
            .collect()
    }

    /// Position of the selection among the visible cards.
    fn position(&self) -> Option<usize> {
        self.visible()
            .iter()
            .position(|index| *index == self.selected)
    }

    fn select_visible(&mut self, position: usize) {
        if let Some(index) = self.visible().get(position) {
            self.selected = *index;
        }
    }

    fn step(&mut self, delta: isize) {
        let count = self.visible().len();
        if count == 0 {
            return;
        }
        let at = self.position().unwrap_or(0) as isize;
        let next = (at + delta).clamp(0, count as isize - 1);
        self.select_visible(next as usize);
    }

    fn set_filter(&mut self, filter: String) {
        self.filter = filter;
        self.first_row = 0;
        if self.position().is_none() {
            self.select_visible(0);
        }
    }

    pub(super) fn selected_card(&self) -> Option<&Card> {
        self.position().map(|_| &self.cards[self.selected])
    }

    /// Apply one key. Typing filters; the arrows follow the grid.
    /// Handle a key under the default keymap (tests).
    #[cfg(test)]
    pub(super) fn key(&mut self, key: &Key, typed: Option<&str>) -> Verdict {
        use crate::keybind::{default_overlay_action, Context};
        let none = winit::keyboard::ModifiersState::empty();
        let overlay = default_overlay_action(Context::Overview, key, none);
        let text = default_overlay_action(Context::Text, key, none);
        self.key_resolved((overlay, text), typed)
    }

    /// Handle a key. `overlay` and `text` are the overview and text-field
    /// contexts' actions for it; `typed` is the text any other key types
    /// into the filter.
    pub(super) fn key_resolved(
        &mut self,
        (overlay, text): (Option<&str>, Option<&str>),
        typed: Option<&str>,
    ) -> Verdict {
        match overlay.or(text) {
            Some("cancel") => return Verdict::Close,
            Some("open") => {
                return match self.selected_card() {
                    Some(card) => Verdict::Open(card.target.clone()),
                    None => Verdict::Stay,
                }
            }
            Some("left") => self.step(-1),
            Some("right") | Some("next") => self.step(1),
            Some("up") => self.step(-(self.columns.max(1) as isize)),
            Some("down") => self.step(self.columns.max(1) as isize),
            Some("first") => self.select_visible(0),
            Some("last") => {
                let count = self.visible().len();
                self.select_visible(count.saturating_sub(1));
            }
            Some("delete_back") => {
                let mut filter = self.filter.clone();
                filter.pop();
                self.set_filter(filter);
            }
            _ => {
                let text: String = typed
                    .unwrap_or_default()
                    .chars()
                    .filter(|c| !c.is_control())
                    .collect();
                if !text.is_empty() {
                    self.set_filter(format!("{}{text}", self.filter));
                }
            }
        }
        Verdict::Stay
    }

    pub(super) fn status(&self) -> serde_json::Value {
        let visible = self.visible();
        serde_json::json!({
            "cards": visible.iter().map(|index| {
                let card = &self.cards[*index];
                serde_json::json!({
                    "title": card.title,
                    "detail": card.detail,
                    "kind": match card.target {
                        Target::Tab { .. } => "tab",
                        Target::Space { .. } => "space",
                    },
                    "current": card.current,
                    "description": card.description,
                    "panes": card.panes,
                    "renders": self.renders.get(&card.target).copied().unwrap_or(0),
                    "preview": match (&card.target, *index == self.selected) {
                        (Target::Space { .. }, _) => "name",
                        (Target::Tab { .. }, true) => "true",
                        (Target::Tab { .. }, false) => "minimap",
                    },
                })
            }).collect::<Vec<_>>(),
            "selected": self.position(),
            "filter": self.filter,
            "columns": self.columns,
            "true_renders": self.true_renders,
            "live": {
                "reduced_motion": self.reduced,
                "refreshes": self.refreshes,
                "minimap_renders": self.minimap_renders,
                "text_refreshes": self.text_refreshes,
                "refresh_due": self.due.is_some() || self.true_due.is_some() || self.text_due.is_some(),
            },
            "reader_rows": self.reader_rows(),
        })
    }

    pub(super) fn reader_rows(&self) -> Vec<String> {
        self.visible()
            .iter()
            .map(|index| self.cards[*index].reader_row())
            .collect()
    }

    pub(super) fn reader_selected(&self) -> usize {
        self.position().unwrap_or(0)
    }

    /// The selected card's preview and label area from the last paint.
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn selected_rect(&self) -> Option<Rect> {
        self.hits
            .iter()
            .find(|(index, _)| *index == self.selected)
            .map(|(_, rect)| *rect)
    }

    /// The card under a pixel, as an index into `cards`.
    fn hit(&self, x: usize, y: usize) -> Option<usize> {
        self.hits
            .iter()
            .find(|(_, rect)| {
                x >= rect.x && y >= rect.y && x < rect.x + rect.w && y < rect.y + rect.h
            })
            .map(|(index, _)| *index)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    Stay,
    Close,
    Open(Target),
}

/// Card grid inside the panel's card area.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Grid {
    pub columns: usize,
    /// Rows that fit; more scroll.
    pub rows: usize,
    pub thumb_w: usize,
    pub thumb_h: usize,
}

/// Pick the column count that gives the largest cards that all fit. When even
/// the smallest readable card does not fit, keep that size and scroll rows.
pub(super) fn grid(
    count: usize,
    area_w: usize,
    area_h: usize,
    aspect: f32,
    label_h: usize,
    gap: usize,
    min_w: usize,
) -> Grid {
    let count = count.max(1);
    let aspect = if aspect.is_finite() && aspect > 0.0 {
        aspect
    } else {
        0.625
    };
    let mut best: Option<Grid> = None;
    for columns in 1..=count {
        let rows = count.div_ceil(columns);
        let by_w = area_w.saturating_sub(gap * (columns - 1)) / columns;
        let cell_h = area_h.saturating_sub(gap * (rows - 1)) / rows;
        let by_h = (cell_h.saturating_sub(label_h) as f32 / aspect) as usize;
        let thumb_w = by_w.min(by_h);
        if best.as_ref().is_none_or(|grid| thumb_w > grid.thumb_w) {
            best = Some(Grid {
                columns,
                rows,
                thumb_w,
                thumb_h: (thumb_w as f32 * aspect) as usize,
            });
        }
    }
    let best = best.unwrap();
    if best.thumb_w >= min_w || min_w == 0 {
        return best;
    }
    let thumb_w = min_w.min(area_w);
    let thumb_h = (thumb_w as f32 * aspect) as usize;
    let columns = ((area_w + gap) / (thumb_w + gap)).max(1);
    let rows = ((area_h + gap) / (thumb_h + label_h + gap)).max(1);
    Grid {
        columns,
        rows,
        thumb_w,
        thumb_h,
    }
}

/// First row to show so the selected row is on screen.
pub(super) fn scroll_rows(first: usize, selected_row: usize, shown: usize) -> usize {
    let shown = shown.max(1);
    if selected_row < first {
        selected_row
    } else if selected_row >= first + shown {
        selected_row + 1 - shown
    } else {
        first
    }
}

/// The title the tab strip shows for a tab.
fn tab_title(host: &HostState, info: &mux::TabInfo) -> String {
    let title = title_row::title_row_decision(title_row::TitleRowInput {
        mode: host.pane_titles,
        handles: info.handles,
        tab_title: info.title.as_str(),
        fixed_name: info.fixed_name.as_deref(),
        pane_title: info.pane_title.as_deref(),
        handle_titles: &info.handle_titles,
        hover_handle: None,
        notice: None,
    })
    .label
    .to_string();
    match &info.git_label {
        Some(git) => format!("{title} · {git}"),
        None => title,
    }
}

fn view_cards(
    host: &HostState,
    mux: &mux::MuxRuntime,
    space: &str,
    in_front: bool,
    cards: &mut Vec<Card>,
) {
    let mails = mux.tab_mail_depths();
    let panes = mux.tab_panes();
    for (index, info) in mux.tab_infos().into_iter().enumerate() {
        let Some(window) = info.window else {
            continue;
        };
        let count = panes.get(index).map_or(1, |(_, panes)| panes.len());
        let detail = if count == 1 {
            format!("1 pane · {space}")
        } else {
            format!("{count} panes · {space}")
        };
        cards.push(Card {
            title: tab_title(host, &info),
            detail,
            description: a11y::tab_description(
                mails.get(index).copied().unwrap_or(0),
                info.unseen,
                info.attention,
            ),
            panes: info.handle_titles.clone(),
            target: Target::Tab {
                owner: mux.space_id.clone(),
                window,
            },
            current: in_front && info.selected,
        });
    }
}

/// Space names of the parked views, read from the saved Spaces. Read once
/// when the overview opens; card refreshes reuse them.
pub(super) type ViewNames = HashMap<Option<String>, Option<String>>;

pub(super) fn view_names(host: &HostState) -> ViewNames {
    host.local_views
        .parked
        .keys()
        .map(|owner| (owner.clone(), local_views::owner_name(owner).ok().flatten()))
        .collect()
}

/// Every card, in order: the Space in front, parked Space views, then the
/// other Spaces on the rail. `names` are the parked views' Space names, read
/// at open; a view parked later has its name read here.
pub(super) fn cards_named(host: &HostState, names: &ViewNames) -> Vec<Card> {
    let mut cards = Vec::new();
    let current = host.space_rail.current.clone();
    let front = current.clone().unwrap_or_else(|| "This window".into());
    view_cards(host, &host.mux, &front, true, &mut cards);
    let mut shown: Vec<Option<String>> = vec![current];
    let mut parked: Vec<(Option<String>, &local_views::Parked)> = host
        .local_views
        .parked
        .iter()
        .filter(|(owner, _)| **owner != host.mux.space_id)
        .map(|(owner, view)| {
            let name = names
                .get(owner)
                .cloned()
                .unwrap_or_else(|| local_views::owner_name(owner).ok().flatten());
            (name, view)
        })
        .collect();
    parked.sort_by(|a, b| a.0.cmp(&b.0));
    for (name, view) in parked {
        let label = name.clone().unwrap_or_else(|| "This window".into());
        view_cards(host, &view.mux, &label, false, &mut cards);
        shown.push(name);
    }
    for name in &host.space_rail.names {
        if shown
            .iter()
            .any(|seen| seen.as_deref() == Some(name.as_str()))
        {
            continue;
        }
        cards.push(Card {
            title: name.clone(),
            detail: "Space · not open in this window".into(),
            description: String::new(),
            panes: Vec::new(),
            target: Target::Space { name: name.clone() },
            current: false,
        });
    }
    cards
}

pub(super) fn is_open(host: &HostState) -> bool {
    host.tab_overview.is_some()
}

/// Open the overview, or close it when it is already up.
pub(super) fn toggle(host: &mut HostState) {
    if host.tab_overview.take().is_some() {
        host.dirty = true;
        host.window.request_redraw();
        return;
    }
    if open_modal(host).is_some() || host.splash.is_some() {
        return;
    }
    let reduced = host.reduced_motion || system_accessibility::read().reduce_motion;
    let names = view_names(host);
    let mut overview = Overview::live(
        cards_named(host, &names),
        reduced,
        content_fingerprint(host),
    );
    overview.names = names;
    host.tab_overview = Some(overview);
    host.dirty = true;
    host.window.request_redraw();
}

/// Sum of the content epochs of every pane the cards can show: the Space
/// in front and the parked Space views. It changes when any of them does.
pub(super) fn content_fingerprint(host: &HostState) -> u64 {
    let mut sum = 0u64;
    let views =
        std::iter::once(&host.mux).chain(host.local_views.parked.values().map(|view| &view.mux));
    for mux in views {
        for (_, panes) in mux.tab_panes() {
            for pane in panes {
                if let Some(runtime) = mux.pane(pane) {
                    sum = sum.wrapping_add(runtime.last_content_epoch);
                }
            }
        }
    }
    sum
}

/// Run after the panes drain. Output under the open overview does not
/// repaint the window by itself (`was_dirty` is the flag before the drain);
/// the cards refresh on their own clock instead, and not at all while
/// reduced motion holds them as a snapshot.
pub(super) fn poll(host: &mut HostState, now: Instant, was_dirty: bool) {
    if host.tab_overview.is_none() {
        return;
    }
    // Something changed this pass, in the drain (output, a title, mail, a
    // closed pane) or before it (a title or name the pmux server pushed).
    let touched = host.dirty;
    if !was_dirty {
        host.dirty = false;
    }
    let fingerprint = content_fingerprint(host);
    let overview = host.tab_overview.as_mut().unwrap();
    match refresh(
        fingerprint != overview.seen,
        overview.reduced,
        overview.last_refresh,
        now,
    ) {
        Refresh::Idle => {
            overview.seen = fingerprint;
            overview.due = None;
        }
        Refresh::Now => {
            overview.seen = fingerprint;
            overview.last_refresh = Some(now);
            overview.due = None;
            overview.refreshes += 1;
            host.dirty = true;
        }
        Refresh::At(at) => overview.due = Some(at),
    }
    let overview = host.tab_overview.as_mut().unwrap();
    if overview.due.is_some_and(|at| at <= now) {
        overview.due = None;
    }
    if overview.true_due.is_some_and(|at| at <= now) {
        overview.true_due = None;
        host.dirty = true;
    }
    // Card text follows the tabs too, on the same clock. Titles and badges
    // are not motion, so reduced motion keeps them current.
    if touched || overview.text_due.is_some_and(|at| at <= now) {
        match overview.text_checked.map(|at| at + LIVE_INTERVAL) {
            Some(due) if due > now => overview.text_due = Some(due),
            _ => {
                let names = std::mem::take(&mut overview.names);
                let cards = cards_named(host, &names);
                let overview = host.tab_overview.as_mut().unwrap();
                overview.names = names;
                overview.text_checked = Some(now);
                overview.text_due = None;
                if overview.replace_cards(cards) {
                    overview.text_refreshes += 1;
                    host.dirty = true;
                }
            }
        }
    }
}

/// When a held-back refresh is due, for the event loop's timer.
pub(super) fn deadline(host: &HostState) -> Option<Instant> {
    let overview = host.tab_overview.as_ref()?;
    [overview.due, overview.true_due, overview.text_due]
        .into_iter()
        .flatten()
        .min()
}

pub(super) fn close(host: &mut HostState) {
    if host.tab_overview.take().is_some() {
        host.dirty = true;
        host.window.request_redraw();
    }
}

/// Route one pressed key. The overview owns the keyboard while it is up.
pub(super) fn dispatch_key(host: &mut HostState, event: &winit::event::KeyEvent) {
    let modifiers = host.modifiers;
    if host
        .keymap
        .action(&event.logical_key, event.physical_key, modifiers)
        == Some(keybind::Action::TabOverview)
    {
        close(host);
        return;
    }
    // Chords are not typing: Ctrl, Alt and Command never add to the filter.
    let chord = modifiers.control_key() || modifiers.alt_key() || modifiers.super_key();
    let typed = if chord { None } else { event.text.as_deref() };
    let overlay = overlay_action(host, keybind::Context::Overview, event);
    let text = text_action(host, event);
    apply_action(host, (overlay, text), typed);
}

/// Apply one key to the open overview by its overview action: move, open
/// or close; any other key types `typed` into the filter.
pub(super) fn apply_action(
    host: &mut HostState,
    actions: (Option<&str>, Option<&str>),
    typed: Option<&str>,
) {
    let Some(overview) = host.tab_overview.as_mut() else {
        return;
    };
    let verdict = overview.key_resolved(actions, typed);
    finish(host, verdict);
}

/// Apply one key under the default keymap (Linux input routing tests).
#[cfg(all(test, target_os = "linux"))]
pub(super) fn apply_key(host: &mut HostState, key: &Key, typed: Option<&str>) {
    use crate::keybind::{default_overlay_action, Context};
    let none = winit::keyboard::ModifiersState::empty();
    let overlay = default_overlay_action(Context::Overview, key, none);
    let text = default_overlay_action(Context::Text, key, none);
    apply_action(host, (overlay, text), typed);
}

fn finish(host: &mut HostState, verdict: Verdict) {
    match verdict {
        Verdict::Stay => {}
        Verdict::Close => {
            host.tab_overview = None;
        }
        Verdict::Open(target) => {
            host.tab_overview = None;
            if let Err(error) = open_target(host, &target) {
                rail_error_toast(host, &format!(" Could not open that tab: {error:#} "));
            }
        }
    }
    host.dirty = true;
    host.window.request_redraw();
}

/// Activate a card for the accessibility tree.
pub(super) fn activate(host: &mut HostState, row: usize) {
    let Some(overview) = host.tab_overview.as_mut() else {
        return;
    };
    overview.select_visible(row);
    let verdict = overview.key_resolved((Some("open"), None), None);
    finish(host, verdict);
}

fn open_target(host: &mut HostState, target: &Target) -> Result<()> {
    match target {
        Target::Space { name } => {
            open_space_from_host(host, name, SpaceOpenMode::Switch);
            Ok(())
        }
        Target::Tab { owner, window } => {
            if host.mux.space_id != *owner {
                local_views::activate_owner(host, owner.clone())?;
            }
            let index = host
                .mux
                .window_ids()
                .iter()
                .position(|id| id == window)
                .context("the tab was closed")?;
            host.mux.select_tab(index)?;
            host.window
                .set_title(&window_title(&host.mux, show_tab_strip(host)));
            Ok(())
        }
    }
}

pub(super) fn handle_pointer(host: &mut HostState, event: &WindowEvent) -> bool {
    if host.tab_overview.is_none() {
        return false;
    }
    fn hit(host: &HostState) -> Option<usize> {
        let (x, y) = host.pointer_px?;
        if !x.is_finite() || !y.is_finite() || x < 0.0 || y < 0.0 {
            return None;
        }
        host.tab_overview.as_ref()?.hit(x as usize, y as usize)
    }
    match event {
        WindowEvent::CursorMoved { position, .. } => {
            host.pointer_px = Some((position.x, position.y));
            host.cursor_cell = None;
            if let Some(index) = hit(host) {
                let overview = host.tab_overview.as_mut().unwrap();
                if overview.selected != index {
                    overview.selected = index;
                    host.dirty = true;
                }
            }
        }
        WindowEvent::CursorLeft { .. } => host.pointer_px = None,
        WindowEvent::MouseInput {
            state: ElementState::Pressed,
            button: MouseButton::Left,
            ..
        } => {
            if let Some(index) = hit(host) {
                let overview = host.tab_overview.as_mut().unwrap();
                overview.selected = index;
                let target = overview.cards[index].target.clone();
                host.suppress_left_release = true;
                finish(host, Verdict::Open(target));
            }
        }
        WindowEvent::MouseInput { .. } | WindowEvent::MouseWheel { .. } | WindowEvent::Ime(_) => {}
        _ => return false,
    }
    host.window.request_redraw();
    true
}

/// The live runtime behind a tab card, if its view is still open.
fn view_for<'a>(host: &'a HostState, owner: &Option<String>) -> Option<&'a mux::MuxRuntime> {
    if host.mux.space_id == *owner {
        Some(&host.mux)
    } else {
        host.local_views.parked.get(owner).map(|view| &view.mux)
    }
}

fn mix(a: [u8; 3], b: [u8; 3], weight: u16) -> [u8; 3] {
    let w = u32::from(weight.min(256));
    std::array::from_fn(|i| ((u32::from(a[i]) * (256 - w) + u32::from(b[i]) * w) / 256) as u8)
}

/// Ink weight of a cell with a glyph. Text at this size is unreadable, so a
/// glyph becomes its cell's background blended toward its foreground.
const INK: u16 = 150;

/// Where a pane sits inside a card, from its cell rectangle in the tab.
fn pane_box(thumb: Rect, rect: CellRect, cols: usize, rows: usize) -> Rect {
    let cols = cols.max(1);
    let rows = rows.max(1);
    let x0 = thumb.x + rect.col * thumb.w / cols;
    let y0 = thumb.y + rect.row * thumb.h / rows;
    let x1 = thumb.x + (rect.col + rect.cols).min(cols) * thumb.w / cols;
    let y1 = thumb.y + (rect.row + rect.rows).min(rows) * thumb.h / rows;
    // A one-pixel seam between panes, none at the card edge.
    let x1 = if x1 < thumb.x + thumb.w {
        x1.saturating_sub(1)
    } else {
        x1
    };
    let y1 = if y1 < thumb.y + thumb.h {
        y1.saturating_sub(1)
    } else {
        y1
    };
    Rect::new(x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0))
}

/// Draw a tab as a cell minimap: every cell a block of its own background,
/// and a cell with a glyph a stroke of ink across the middle of its row, so
/// text reads as lines.
pub(super) fn paint_minimap(
    theme: &theme::Theme,
    mux: &mux::MuxRuntime,
    window: WindowId,
    buffer: &mut [u32],
    stride: usize,
    thumb: Rect,
) -> bool {
    let Ok(rects) = mux.window_rects(window) else {
        return false;
    };
    let mut backgrounds: Vec<u32> = Vec::new();
    let mut inks: Vec<Option<u32>> = Vec::new();
    for (pane, rect) in rects {
        let Some(runtime) = mux.pane(pane) else {
            continue;
        };
        let content = runtime.content();
        let (pc, pr) = (content.columns(), content.rows());
        let area = pane_box(thumb, rect, mux.cols(), mux.rows());
        if pc == 0 || pr == 0 || area.w == 0 || area.h == 0 {
            continue;
        }
        let mut cached = usize::MAX;
        for py in 0..area.h {
            let row = py * pr / area.h;
            if row != cached {
                cached = row;
                backgrounds.clear();
                inks.clear();
                for col in 0..pc {
                    let (fg, bg, ink) = content
                        .cell(row, col)
                        .map(|cell| cell.preview_colors(theme))
                        .unwrap_or((theme.default_fg, theme.default_bg, false));
                    backgrounds.push(raster::pack_argb(raster::OPAQUE_ALPHA, bg));
                    inks.push(
                        ink.then(|| raster::pack_argb(raster::OPAQUE_ALPHA, mix(bg, fg, INK))),
                    );
                }
            }
            let band = ink_band(py, row, pr, area.h);
            let y = area.y + py;
            let start = y * stride + area.x;
            let Some(line) = buffer.get_mut(start..start + area.w) else {
                continue;
            };
            for (px, out) in line.iter_mut().enumerate() {
                let col = px * pc / area.w;
                *out = match inks[col] {
                    Some(ink) if band => ink,
                    _ => backgrounds[col],
                };
            }
        }
    }
    true
}

/// Whether pixel row `py`, inside cell row `row`, carries ink. Rows at least
/// three pixels tall ink their middle only; shorter rows ink every pixel.
fn ink_band(py: usize, row: usize, rows: usize, height: usize) -> bool {
    if height < 3 * rows {
        return true;
    }
    // Position inside the cell row, in units of 1/height of a cell.
    let within = py * rows - row * height;
    within * 10 >= height * 3 && within * 4 < height * 3
}

/// Average `src` (`sw`×`sh`) down to `dw`×`dh`, opaque.
pub(super) fn box_downscale(src: &[u32], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<u32> {
    let mut out = vec![0u32; dw * dh];
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 || src.len() < sw * sh {
        return out;
    }
    for dy in 0..dh {
        let y0 = dy * sh / dh;
        let y1 = ((dy + 1) * sh / dh).max(y0 + 1).min(sh);
        for dx in 0..dw {
            let x0 = dx * sw / dw;
            let x1 = ((dx + 1) * sw / dw).max(x0 + 1).min(sw);
            let mut sum = [0u64; 3];
            for y in y0..y1 {
                for px in &src[y * sw + x0..y * sw + x1] {
                    let [r, g, b] = raster::unpack_rgb(*px);
                    sum[0] += u64::from(r);
                    sum[1] += u64::from(g);
                    sum[2] += u64::from(b);
                }
            }
            let n = ((y1 - y0) * (x1 - x0)) as u64;
            out[dy * dw + dx] = raster::pack_argb(
                raster::OPAQUE_ALPHA,
                [(sum[0] / n) as u8, (sum[1] / n) as u8, (sum[2] / n) as u8],
            );
        }
    }
    out
}

/// Render a tab at full size off screen, then scale it to the card.
fn true_render(
    host: &HostState,
    mux: &mux::MuxRuntime,
    window: WindowId,
    w: usize,
    h: usize,
) -> Option<Vec<u32>> {
    let rects = mux.window_rects(window).ok()?;
    let (cell_w, cell_h) = (host.font.cell_w.max(1), host.font.cell_h.max(1));
    let full_w = mux.cols() * cell_w;
    let full_h = mux.rows() * cell_h;
    if full_w == 0 || full_h == 0 {
        return None;
    }
    let mut full =
        vec![raster::pack_argb(raster::OPAQUE_ALPHA, host.theme.pane_backdrop); full_w * full_h];
    for (pane, rect) in rects {
        let Some(runtime) = mux.pane(pane) else {
            continue;
        };
        let x = rect.col * cell_w;
        let y = rect.row * cell_h;
        let cw = (rect.cols * cell_w).min(full_w.saturating_sub(x));
        let ch = (rect.rows * cell_h).min(full_h.saturating_sub(y));
        match runtime.content() {
            #[cfg(native_transport)]
            content::Content::Native(scene) => raster::native_raster::rasterize(
                raster::native_raster::Paint {
                    scene,
                    theme: &host.theme,
                    font: &host.font,
                    selection: None,
                    cursor: false,
                    blink_on: false,
                    background: ScreenPaint::default(),
                },
                raster::native_raster::Target {
                    buffer: &mut full,
                    stride: full_w,
                    rect: [x, y, cw, ch],
                },
            ),
            content::Content::Classic { screen, scroll } => {
                rasterize_screen_at_with_theme_options_filtered(
                    &host.theme,
                    screen,
                    &host.font,
                    false,
                    runtime.emulator.cursor_shape(),
                    scroll,
                    None,
                    &mut full,
                    full_w,
                    x,
                    y,
                    cw,
                    ch,
                    host.font_ligatures,
                    &host.font_features,
                    ScreenPaint::default(),
                    &[],
                    screen.scrolled_lines(),
                    None,
                    None,
                )
            }
        }
    }
    Some(box_downscale(&full, full_w, full_h, w, h))
}

/// Sum of the content epochs of a tab's panes: changes when any pane does.
fn tab_epoch(mux: &mux::MuxRuntime, window: WindowId) -> u64 {
    mux.window_rects(window)
        .map(|rects| {
            rects
                .iter()
                .filter_map(|(pane, _)| mux.pane(*pane))
                .fold(0u64, |sum, pane| sum.wrapping_add(pane.last_content_epoch))
        })
        .unwrap_or(0)
}

fn blit(buffer: &mut [u32], stride: usize, at: Rect, pixels: &[u32]) {
    for row in 0..at.h {
        let start = (at.y + row) * stride + at.x;
        if let (Some(dst), Some(src)) = (
            buffer.get_mut(start..start + at.w),
            pixels.get(row * at.w..(row + 1) * at.w),
        ) {
            dst.copy_from_slice(src);
        }
    }
}

/// Shorten `text` with an ellipsis so it fits in `max` pixels.
fn fit(face: Face, px: f32, text: &str, max: f32) -> String {
    if graphite::text_width(face, px, text) <= max {
        return text.to_string();
    }
    let mut chars: Vec<char> = text.chars().collect();
    while !chars.is_empty() {
        chars.pop();
        let candidate: String = chars.iter().collect::<String>() + "…";
        if graphite::text_width(face, px, &candidate) <= max {
            return candidate;
        }
    }
    String::new()
}

const KEYS: &str = "←→↑↓ move · Enter open · Esc close · type to filter";

pub(super) fn paint(host: &mut HostState, buffer: &mut [u32], width: usize, height: usize) {
    let Some(mut overview) = host.tab_overview.take() else {
        return;
    };
    paint_overview(host, &mut overview, buffer, width, height);
    host.tab_overview = Some(overview);
}

fn paint_overview(
    host: &HostState,
    overview: &mut Overview,
    buffer: &mut [u32],
    width: usize,
    height: usize,
) {
    let chrome = host.mux.geom().chrome;
    let tok = graphite::theme_tokens(&host.theme);
    let accent = graphite::accent(&tok, focus_border_rgb(host.focus_border));
    let surface = host_overlay_surface(host);
    let s = |v: f32| chrome.px(v).max(1);
    let title_px = s(18.0) as f32;
    let label_px = s(13.5) as f32;
    let small_px = s(12.0) as f32;
    let margin = s(24.0);
    let pad = s(20.0);
    let gap = s(18.0);
    let line_h = s(20.0);
    let panel = Rect::new(
        margin.min(width / 2),
        margin.min(height / 2),
        width.saturating_sub(2 * margin),
        height.saturating_sub(2 * margin),
    );
    if panel.w < s(120.0) || panel.h < s(120.0) {
        return;
    }
    graphite_overlays::modal_panel(buffer, width, panel, &tok, surface);
    let right = panel.x + panel.w;
    let bottom = panel.y + panel.h;
    let clip = (panel.x + pad, right.saturating_sub(pad));

    // Header: title, filter, count.
    let header_y = panel.y + pad + s(12.0);
    graphite::draw_text(
        buffer,
        width,
        clip.0 as f32,
        header_y as f32,
        Face::SemiBold,
        title_px,
        "Tabs",
        tok.text_strong,
        clip.0,
        clip.1,
    );
    let filter_x =
        clip.0 + graphite::text_width(Face::SemiBold, title_px, "Tabs").ceil() as usize + s(18.0);
    let (filter_text, filter_color) = if overview.filter.is_empty() {
        ("Type to filter".to_string(), tok.muted)
    } else {
        (format!("{}▏", overview.filter), tok.text_strong)
    };
    graphite::draw_text(
        buffer,
        width,
        filter_x as f32,
        header_y as f32,
        Face::Regular,
        label_px,
        &filter_text,
        filter_color,
        clip.0,
        clip.1,
    );
    let visible = overview.visible();
    let count = match visible.len() {
        1 => "1 card".to_string(),
        n => format!("{n} cards"),
    };
    let count_w = graphite::text_width(Face::Regular, small_px, &count).ceil() as usize;
    graphite::draw_text(
        buffer,
        width,
        clip.1.saturating_sub(count_w) as f32,
        header_y as f32,
        Face::Regular,
        small_px,
        &count,
        tok.muted,
        clip.0,
        clip.1,
    );

    // Cards.
    let area_top = header_y + s(12.0) + gap;
    let keys_y = bottom.saturating_sub(pad + s(6.0));
    let area_bottom = keys_y.saturating_sub(s(10.0) + gap);
    let area = Rect::new(
        clip.0,
        area_top,
        clip.1.saturating_sub(clip.0),
        area_bottom.saturating_sub(area_top),
    );
    let aspect = {
        let geom = host.mux.geom();
        let w = (host.mux.cols() * geom.cell_w).max(1);
        let h = (host.mux.rows() * geom.cell_h).max(1);
        h as f32 / w as f32
    };
    let label_h = s(8.0) + 2 * line_h;
    let grid = grid(
        visible.len(),
        area.w,
        area.h,
        aspect,
        label_h,
        gap,
        s(160.0),
    );
    overview.columns = grid.columns;
    let selected_pos = overview.position();
    if let Some(at) = selected_pos {
        overview.first_row = scroll_rows(overview.first_row, at / grid.columns, grid.rows);
    }
    overview.hits.clear();
    if visible.is_empty() {
        graphite::draw_text(
            buffer,
            width,
            area.x as f32,
            (area.y + line_h) as f32,
            Face::Regular,
            label_px,
            "No tab or Space matches.",
            tok.muted,
            clip.0,
            clip.1,
        );
    }
    let inputs = RenderInputs::of(host);
    let now = Instant::now();
    // Reduced motion: a new selection takes a new snapshot of every card.
    if overview.reduced && overview.snapshot_selected != overview.selected {
        overview.snapshot_selected = overview.selected;
        overview.minimaps.clear();
        overview.true_render = None;
    }
    let ground = raster::pack_argb(raster::OPAQUE_ALPHA, tok.ground);
    let used_w = grid.columns * grid.thumb_w + grid.columns.saturating_sub(1) * gap;
    let left = area.x + area.w.saturating_sub(used_w) / 2;
    let first = overview.first_row * grid.columns;
    for (slot, index) in visible
        .iter()
        .enumerate()
        .skip(first)
        .take(grid.columns * grid.rows)
    {
        let local = slot - first;
        let (col, row) = (local % grid.columns, local / grid.columns);
        let x = left + col * (grid.thumb_w + gap);
        let y = area.y + row * (grid.thumb_h + label_h + gap);
        let thumb = Rect::new(x, y, grid.thumb_w, grid.thumb_h);
        let card = &overview.cards[*index];
        let selected = *index == overview.selected;
        overview.hits.push((
            *index,
            Rect::new(x, y, grid.thumb_w, grid.thumb_h + label_h),
        ));
        graphite::fill_round_rect(buffer, width, thumb, 0.0, tok.ground, 255);
        let drawn = match &card.target {
            Target::Tab { owner, window } => match view_for(host, owner) {
                Some(mux) if selected => {
                    let epoch = if overview.reduced {
                        0
                    } else {
                        tab_epoch(mux, *window)
                    };
                    let key = (card.target.clone(), thumb.w, thumb.h, epoch);
                    let cached = overview.true_render.as_ref();
                    let stale = cached.is_none_or(|cached| !cached.fits(&key, &inputs));
                    // Only newer content on the same card waits for the
                    // interval; a new card, size, theme or font renders now.
                    let only_content = cached.is_some_and(|cached| {
                        cached.inputs == inputs
                            && (&cached.key.0, cached.key.1, cached.key.2) == (&key.0, key.1, key.2)
                    });
                    let held = overview
                        .last_true_at
                        .map(|at| at + TRUE_RENDER_INTERVAL)
                        .filter(|due| stale && only_content && *due > now);
                    if let Some(due) = held {
                        overview.true_due = Some(due);
                    } else if stale {
                        overview.true_renders += 1;
                        *overview.renders.entry(card.target.clone()).or_default() += 1;
                        overview.last_true_at = Some(now);
                        overview.true_render = true_render(host, mux, *window, thumb.w, thumb.h)
                            .map(|pixels| TrueRender {
                                key,
                                inputs: inputs.clone(),
                                pixels,
                            });
                    }
                    match &overview.true_render {
                        Some(cached) => {
                            blit(buffer, width, thumb, &cached.pixels);
                            true
                        }
                        None => false,
                    }
                }
                Some(mux) => {
                    let epoch = if overview.reduced {
                        0
                    } else {
                        tab_epoch(mux, *window)
                    };
                    let key = (thumb.w, thumb.h, epoch);
                    let fresh = overview
                        .minimaps
                        .get(&card.target)
                        .is_some_and(|cached| cached.key == key && cached.inputs == inputs);
                    if !fresh {
                        let mut pixels = vec![ground; thumb.w * thumb.h];
                        let area = Rect::new(0, 0, thumb.w, thumb.h);
                        if paint_minimap(&host.theme, mux, *window, &mut pixels, thumb.w, area) {
                            overview.minimap_renders += 1;
                            *overview.renders.entry(card.target.clone()).or_default() += 1;
                            overview.minimaps.insert(
                                card.target.clone(),
                                CardCache {
                                    key,
                                    inputs: inputs.clone(),
                                    pixels,
                                },
                            );
                        } else {
                            overview.minimaps.remove(&card.target);
                        }
                    }
                    match overview.minimaps.get(&card.target) {
                        Some(cached) => {
                            blit(buffer, width, thumb, &cached.pixels);
                            true
                        }
                        None => false,
                    }
                }
                None => false,
            },
            Target::Space { .. } => false,
        };
        if !drawn {
            graphite::fill_round_rect(buffer, width, thumb, 0.0, tok.field, 255);
            let name = fit(
                Face::SemiBold,
                label_px,
                &card.title,
                thumb.w.saturating_sub(2 * s(10.0)) as f32,
            );
            let name_w = graphite::text_width(Face::SemiBold, label_px, &name).ceil() as usize;
            graphite::draw_text(
                buffer,
                width,
                (thumb.x + thumb.w.saturating_sub(name_w) / 2) as f32,
                (thumb.y + thumb.h / 2) as f32,
                Face::SemiBold,
                label_px,
                &name,
                tok.text_strong,
                thumb.x,
                thumb.x + thumb.w,
            );
        }
        // Selection: a thick accent ring outside the card, not colour alone.
        let ring = s(3.0) as f32;
        if selected {
            graphite::stroke_round_rect(
                buffer,
                width,
                thumb.x as f32 - ring - 1.0,
                thumb.y as f32 - ring - 1.0,
                (thumb.x + thumb.w) as f32 + ring + 1.0,
                (thumb.y + thumb.h) as f32 + ring + 1.0,
                s(6.0) as f32,
                ring,
                accent,
            );
        } else {
            graphite::stroke_round_rect(
                buffer,
                width,
                thumb.x as f32 - 1.0,
                thumb.y as f32 - 1.0,
                (thumb.x + thumb.w) as f32 + 1.0,
                (thumb.y + thumb.h) as f32 + 1.0,
                s(3.0) as f32,
                1.0,
                tok.hairline,
            );
        }
        let label_max = thumb.w as f32;
        let title = fit(
            if selected {
                Face::SemiBold
            } else {
                Face::Regular
            },
            label_px,
            &card.title,
            label_max,
        );
        let ty = thumb.y + thumb.h + s(8.0) + line_h / 2;
        graphite::draw_text(
            buffer,
            width,
            x as f32,
            ty as f32,
            if selected {
                Face::SemiBold
            } else {
                Face::Regular
            },
            label_px,
            &title,
            tok.text_strong,
            x,
            x + thumb.w,
        );
        let detail = if card.current {
            format!("{} · current", card.detail)
        } else {
            card.detail.clone()
        };
        let detail = fit(Face::Regular, small_px, &detail, label_max);
        graphite::draw_text(
            buffer,
            width,
            x as f32,
            (ty + line_h) as f32,
            Face::Regular,
            small_px,
            &detail,
            tok.muted,
            x,
            x + thumb.w,
        );
    }
    graphite::draw_text(
        buffer,
        width,
        clip.0 as f32,
        keys_y as f32,
        Face::Regular,
        small_px,
        KEYS,
        tok.muted,
        clip.0,
        clip.1,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remapped_overview_keys_act_and_the_old_keys_do_not() {
        use crate::keybind::{action_in, keymap_from_contexts, Context};
        let keymap =
            keymap_from_contexts("[key_contexts.overview]\nright = \"l\"\ncancel = \"q\"\n");
        let none = winit::keyboard::ModifiersState::empty();
        let mut view = overview(&["one", "two", "three"], 0);
        let press = |view: &mut Overview, key: Key, typed: Option<&str>| {
            let overlay = action_in(&keymap, Context::Overview, &key, none);
            view.key_resolved((overlay, None), typed)
        };
        let start = view.position();
        press(&mut view, Key::Character("l".into()), Some("l"));
        assert_ne!(view.position(), start, "L moves right");
        assert_eq!(view.filter, "", "a bound key does not type");
        let moved = view.position();
        press(&mut view, Key::Named(NamedKey::ArrowRight), None);
        assert_eq!(view.position(), moved, "Right no longer moves");
        assert_eq!(
            press(&mut view, Key::Named(NamedKey::Escape), None),
            Verdict::Stay
        );
        assert_eq!(
            press(&mut view, Key::Character("q".into()), Some("q")),
            Verdict::Close
        );
    }

    fn card(title: &str, current: bool) -> Card {
        Card {
            title: title.into(),
            detail: "1 pane · work".into(),
            description: String::new(),
            panes: vec![title.into()],
            target: Target::Space { name: title.into() },
            current,
        }
    }

    fn overview(titles: &[&str], current: usize) -> Overview {
        Overview::new(
            titles
                .iter()
                .enumerate()
                .map(|(index, title)| card(title, index == current))
                .collect(),
        )
    }

    #[test]
    fn opens_on_the_current_tab_and_arrows_follow_the_grid() {
        let mut view = overview(&["a", "b", "c", "d", "e"], 2);
        assert_eq!(view.selected, 2);
        view.columns = 2;
        assert_eq!(
            view.key(&Key::Named(NamedKey::ArrowDown), None),
            Verdict::Stay
        );
        assert_eq!(view.selected, 4);
        view.key(&Key::Named(NamedKey::ArrowDown), None);
        assert_eq!(view.selected, 4, "the last row stays put");
        view.key(&Key::Named(NamedKey::ArrowUp), None);
        view.key(&Key::Named(NamedKey::ArrowLeft), None);
        assert_eq!(view.selected, 1);
        view.key(&Key::Named(NamedKey::Home), None);
        assert_eq!(view.selected, 0);
        view.key(&Key::Named(NamedKey::ArrowLeft), None);
        assert_eq!(view.selected, 0, "no wrap past the first card");
        view.key(&Key::Named(NamedKey::End), None);
        assert_eq!(view.selected, 4);
    }

    #[test]
    fn typing_filters_and_enter_opens_the_match() {
        let mut view = overview(&["build", "logs", "editor"], 0);
        view.key(&Key::Character("l".into()), Some("l"));
        view.key(&Key::Character("o".into()), Some("o"));
        assert_eq!(view.filter, "lo");
        assert_eq!(view.visible(), vec![1]);
        assert_eq!(view.selected, 1, "the selection moves onto the first match");
        assert_eq!(
            view.key(&Key::Named(NamedKey::Enter), None),
            Verdict::Open(Target::Space {
                name: "logs".into()
            })
        );
        view.key(&Key::Character("z".into()), Some("z"));
        assert!(view.visible().is_empty());
        assert_eq!(view.key(&Key::Named(NamedKey::Enter), None), Verdict::Stay);
        view.key(&Key::Named(NamedKey::Backspace), None);
        assert_eq!(view.filter, "lo");
        assert_eq!(
            view.key(&Key::Named(NamedKey::Escape), None),
            Verdict::Close
        );
    }

    #[test]
    fn control_text_never_reaches_the_filter() {
        let mut view = overview(&["a"], 0);
        view.key(&Key::Character("\u{7}".into()), Some("\u{7}"));
        assert_eq!(view.filter, "");
    }

    #[test]
    fn reader_rows_name_state_and_panes() {
        let mut first = card("build", true);
        first.description = "2 mail, unseen".into();
        first.panes = vec!["cargo".into(), "shell".into()];
        let view = Overview::new(vec![first, card("logs", false)]);
        assert_eq!(
            view.reader_rows(),
            vec![
                "build, 1 pane · work, current tab, 2 mail, unseen. Panes: cargo, shell"
                    .to_string(),
                "logs, 1 pane · work".to_string(),
            ]
        );
        assert_eq!(view.reader_selected(), 0);
    }

    #[test]
    fn grid_picks_the_largest_cards_that_fit() {
        // Four 16:10 cards in a wide area: two by two beats one row of four.
        let g = grid(4, 1000, 700, 0.625, 40, 20, 100);
        assert_eq!((g.columns, g.rows), (2, 2));
        assert!(2 * (g.thumb_h + 40) + 20 <= 700);
        assert!(2 * g.thumb_w + 20 <= 1000);
        // One card fills the width it can.
        let one = grid(1, 1000, 700, 0.625, 40, 20, 100);
        assert_eq!(one.columns, 1);
        assert_eq!(one.thumb_w, 1000);
        // Too many cards: keep the minimum size and scroll rows.
        let many = grid(60, 1000, 700, 0.625, 40, 20, 160);
        assert_eq!(many.thumb_w, 160);
        assert_eq!(many.columns, 5);
        assert!(many.rows * (many.thumb_h + 40 + 20) <= 700 + 20);
    }

    #[test]
    fn scrolling_keeps_the_selected_row_on_screen() {
        assert_eq!(scroll_rows(0, 1, 3), 0);
        assert_eq!(scroll_rows(0, 5, 3), 3);
        assert_eq!(scroll_rows(4, 2, 3), 2);
    }

    #[test]
    fn panes_get_their_share_of_the_card_with_a_seam_between() {
        let thumb = Rect::new(10, 20, 100, 50);
        let left = pane_box(
            thumb,
            CellRect {
                col: 0,
                row: 0,
                cols: 40,
                rows: 20,
            },
            80,
            20,
        );
        let right = pane_box(
            thumb,
            CellRect {
                col: 40,
                row: 0,
                cols: 40,
                rows: 20,
            },
            80,
            20,
        );
        assert_eq!(left, Rect::new(10, 20, 49, 50));
        assert_eq!(right, Rect::new(60, 20, 50, 50));
    }

    #[test]
    fn ink_sits_in_the_middle_of_tall_rows_and_fills_short_ones() {
        // Two cell rows over 20 pixels: each row is 10 pixels, ink from 30% to 75%.
        let inked: Vec<usize> = (0..20)
            .filter(|py| ink_band(*py, py * 2 / 20, 2, 20))
            .collect();
        assert_eq!(inked, vec![3, 4, 5, 6, 7, 13, 14, 15, 16, 17]);
        // Rows under three pixels ink everything.
        assert!((0..4).all(|py| ink_band(py, py * 2 / 4, 2, 4)));
    }

    #[test]
    fn a_cached_render_is_reused_only_while_every_input_holds() {
        let themes = crate::theme::builtins();
        let inputs = RenderInputs {
            theme: themes[0].clone(),
            font_path: Some("fonts/a.ttf".into()),
            font_fallback: vec!["fonts/b.ttf".into()],
            font: "mono".into(),
            font_px: 14.0f32.to_bits(),
            cell: (8, 17),
            pending_glyphs: 0,
            ligatures: false,
            features: Vec::new(),
        };
        let key = (
            Target::Space {
                name: "work".into(),
            },
            200,
            120,
            7,
        );
        let cached = TrueRender {
            key: key.clone(),
            inputs: inputs.clone(),
            pixels: Vec::new(),
        };
        assert!(cached.fits(&key, &inputs));
        let other = themes
            .iter()
            .find(|theme| theme.default_bg != themes[0].default_bg)
            .unwrap();
        for changed in [
            RenderInputs {
                theme: other.clone(),
                ..inputs.clone()
            },
            RenderInputs {
                font_px: 16.0f32.to_bits(),
                ..inputs.clone()
            },
            RenderInputs {
                pending_glyphs: 1,
                ..inputs.clone()
            },
            RenderInputs {
                features: vec!["calt".into()],
                ..inputs.clone()
            },
            // Another file with the same face name and metrics.
            RenderInputs {
                font_path: Some("fonts/a2.ttf".into()),
                ..inputs.clone()
            },
            RenderInputs {
                font_fallback: Vec::new(),
                ..inputs.clone()
            },
        ] {
            assert!(!cached.fits(&key, &changed), "{changed:?}");
        }
        assert!(
            !cached.fits(&(key.0.clone(), 200, 120, 8), &inputs),
            "new content"
        );
    }

    #[test]
    fn new_card_text_keeps_the_selection_on_the_same_card() {
        let mut view = overview(&["a", "b", "c"], 1);
        assert!(
            !view.replace_cards(view.cards.clone()),
            "same cards: nothing to show"
        );
        // A tab opens in front of the selected one and another is renamed.
        let mut cards = vec![card("new", false)];
        cards.extend(view.cards.clone());
        cards[3].title = "c renamed".into();
        assert!(view.replace_cards(cards));
        assert_eq!(view.selected_card().unwrap().title, "b");
        assert_eq!(view.cards[3].title, "c renamed");
        // The selected tab closes: the selection stays at its place.
        let cards: Vec<Card> = view
            .cards
            .iter()
            .filter(|card| card.title != "b")
            .cloned()
            .collect();
        assert!(view.replace_cards(cards));
        assert_eq!(view.selected_card().unwrap().title, "c renamed");
        // A filter that matches only a card that then closes leaves nothing
        // selected, and clearing the filter brings a selection back.
        for letter in ["r", "e", "n"] {
            view.key(&Key::Character(letter.into()), Some(letter));
        }
        assert_eq!(view.selected_card().unwrap().title, "c renamed");
        let rest = view
            .cards
            .iter()
            .filter(|card| card.title != "c renamed")
            .cloned()
            .collect();
        assert!(view.replace_cards(rest));
        assert!(view.selected_card().is_none());
        assert_eq!(view.key(&Key::Named(NamedKey::Enter), None), Verdict::Stay);
        for _ in 0..3 {
            view.key(&Key::Named(NamedKey::Backspace), None);
        }
        assert!(view.selected_card().is_some());
    }

    #[test]
    fn output_under_the_overview_refreshes_at_most_once_an_interval() {
        let now = Instant::now();
        assert_eq!(refresh(false, false, None, now), Refresh::Idle);
        assert_eq!(refresh(true, false, None, now), Refresh::Now);
        let last = now - LIVE_INTERVAL / 2;
        assert_eq!(
            refresh(true, false, Some(last), now),
            Refresh::At(last + LIVE_INTERVAL)
        );
        assert_eq!(
            refresh(true, false, Some(now - LIVE_INTERVAL), now),
            Refresh::Now
        );
        // Reduced motion holds the snapshot however much changes.
        assert_eq!(refresh(true, true, None, now), Refresh::Idle);
        assert_eq!(
            refresh(true, true, Some(now - LIVE_INTERVAL * 10), now),
            Refresh::Idle
        );
    }

    #[test]
    fn box_downscale_averages_each_block() {
        let white = raster::pack_argb(255, [255, 255, 255]);
        let black = raster::pack_argb(255, [0, 0, 0]);
        // 4x2 source: left half white, right half black, scaled to 2x1.
        let src = vec![white, white, black, black, white, white, black, black];
        let out = box_downscale(&src, 4, 2, 2, 1);
        assert_eq!(out, vec![white, black]);
        // A checker averages to grey.
        let checker = vec![white, black, black, white];
        let grey = box_downscale(&checker, 2, 2, 1, 1);
        assert_eq!(raster::unpack_rgb(grey[0]), [127, 127, 127]);
    }

    #[test]
    fn card_labels_read_on_the_panel_in_every_theme() {
        for theme in crate::theme::builtins() {
            let tok = graphite::theme_tokens(theme);
            for (fg, bg) in [
                (tok.text_strong, tok.panel),
                (tok.muted, tok.panel),
                (tok.text_strong, tok.field),
            ] {
                assert!(
                    raster::contrast_ratio(fg, bg) >= 4.5,
                    "{}: {fg:?} on {bg:?}",
                    theme.id
                );
            }
        }
    }
}
