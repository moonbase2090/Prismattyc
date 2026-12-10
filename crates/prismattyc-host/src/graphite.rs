//! Graphite chrome (#104): design tokens, the bundled chrome font, and the
//! tabs bar.
//!
//! Everything here is reached only when `chrome_style = "graphite"`. Classic
//! paint, layout, and hit-testing never call into this module. Layout and
//! hit-testing share [`BarLayout`], so a click lands where the paint put the
//! chip.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use fontdue::{Font, FontSettings};

use crate::config::BarColor;
use crate::mux::{ChromeGeom, StripHit};
#[cfg(test)]
use crate::raster::contrast_ratio;
use crate::raster::{alpha_of, mix_rgb, pack_argb, raise_alpha, unpack_rgb};
#[cfg(test)]
const AA: f32 = 4.5;
use crate::theme::{Theme, ThemeVariant};

pub(crate) type Rgb = graphite_core::Rgb;
pub(crate) type Tokens = graphite_core::Tokens;
#[allow(dead_code)]
pub(crate) const DARK: Tokens = graphite_core::DARK;
#[allow(dead_code)]
pub(crate) const LIGHT: Tokens = graphite_core::LIGHT;

fn core_variant(variant: ThemeVariant) -> graphite_core::ThemeVariant {
    match variant {
        ThemeVariant::Dark => graphite_core::ThemeVariant::Dark,
        ThemeVariant::Light => graphite_core::ThemeVariant::Light,
    }
}

fn theme_source(theme: &Theme) -> graphite_core::ThemeSource {
    graphite_core::ThemeSource {
        id: theme.id.clone(),
        variant: core_variant(theme.variant),
        chrome_bg: theme.chrome_bg,
        chrome_fg: theme.chrome_fg,
        default_bg: theme.default_bg,
        default_fg: theme.default_fg,
        tab_active_bg: theme.tab_active_bg,
        pane_backdrop: theme.pane_backdrop,
        pane_border: theme.pane_border,
        active_badge: theme.active_badge,
        unseen_badge: theme.unseen_badge,
        attention_badge: theme.attention_badge,
        ansi: theme.ansi,
    }
}

fn core_bar(bar: BarColor) -> graphite_core::BarColor {
    match bar {
        BarColor::Graphite => graphite_core::BarColor::Graphite,
        BarColor::Harbor => graphite_core::BarColor::Harbor,
        BarColor::Moss => graphite_core::BarColor::Moss,
        BarColor::Plum => graphite_core::BarColor::Plum,
    }
}

fn host_bar(bar: graphite_core::BarColor) -> BarColor {
    match bar {
        graphite_core::BarColor::Graphite => BarColor::Graphite,
        graphite_core::BarColor::Harbor => BarColor::Harbor,
        graphite_core::BarColor::Moss => BarColor::Moss,
        graphite_core::BarColor::Plum => BarColor::Plum,
    }
}

/// Return the core token set for a host theme variant.
#[allow(dead_code)]
pub(crate) fn tokens(variant: ThemeVariant) -> &'static Tokens {
    graphite_core::tokens(core_variant(variant))
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Design(pub f32);

impl Design {
    pub(crate) fn px(self, chrome: ChromeGeom) -> usize {
        chrome.px(self.0)
    }
}

/// Tabs bar height.
pub(crate) const TABS_BAR_H: Design = Design(44.0);
/// Combined sidebar tree width (issue #113).
#[allow(dead_code)]
pub(crate) const SIDEBAR_W: Design = Design(256.0);
/// Pane title row height, inside the pane slot.
pub(crate) const PANE_HEADER_H: f32 = 28.0;
/// Bottom (or top) spaces bar height.
pub(crate) const RAIL_H: Design = Design(30.0);
/// Window edge, pane gap, and pane padding defaults when the user has not
/// set `window_padding_px`, `pane_gap_px`, or `pane_padding_px`.
pub(crate) const WINDOW_PAD: Design = Design(8.0);
pub(crate) const PANE_GAP: Design = Design(8.0);
pub(crate) const PANE_PAD: Design = Design(12.0);
const PANE_RADIUS: f32 = 8.0;
const HEADER_PAD_X: f32 = 12.0;
const HEADER_TEXT: f32 = 12.0;
const HEADER_DOT: f32 = 6.0;
const RAIL_CHIP_H: f32 = 22.0;
const RAIL_CHIP_PAD_X: f32 = 9.0;
const RAIL_TEXT: f32 = 12.0;
const RAIL_DOT: f32 = 6.0;
const RAIL_CLOSE_W: f32 = 18.0;
const RAIL_PLUS_LABEL: &str = "+ New space";

const CHIP_RADIUS: f32 = 6.0;
const CHIP_PAD_X: f32 = 12.0;
const DOT: f32 = 7.0;
const INNER_GAP: f32 = 8.0;
const UNDERLINE_H: f32 = 2.0;
const UNDERLINE_INSET: f32 = 10.0;
const ICON: f32 = 14.0;
const STROKE: f32 = 1.4;
const TAB_TEXT: f32 = 13.0;
const META_TEXT: f32 = 12.0;
const PILL_TEXT: f32 = 11.0;
const PILL_PAD_X: f32 = 6.0;
const PILL_H: f32 = 16.0;
const CMD_TEXT: f32 = 12.5;
pub(crate) const KEY_TEXT: f32 = 11.0;
pub(crate) const KEY_PAD_X: f32 = 6.0;
pub(crate) const KEY_H: f32 = 18.0;

#[allow(dead_code)]
const fn rgb(hex: u32) -> Rgb {
    [(hex >> 16) as u8, (hex >> 8) as u8, hex as u8]
}

pub(crate) fn uses_brief(theme: &Theme) -> bool {
    graphite_core::uses_brief(&theme_source(theme))
}

/// Graphite tokens for the selected host theme.
pub(crate) fn theme_tokens(theme: &Theme) -> Tokens {
    graphite_core::theme_tokens(&theme_source(theme))
}

#[allow(dead_code)]
pub(crate) fn bar_fills(bar: BarColor, variant: ThemeVariant) -> (Rgb, Rgb) {
    graphite_core::bar_fills(core_bar(bar), core_variant(variant))
}

/// Theme tokens with an explicit bar preset applied to both bars.
pub(crate) fn bar_tokens(theme: &Theme, bar: Option<BarColor>) -> Tokens {
    graphite_core::bar_tokens(&theme_source(theme), bar.map(core_bar))
}

/// Display name for the bar preset cycle.
pub(crate) fn bar_color_name(bar: Option<BarColor>) -> &'static str {
    graphite_core::bar_color_name(bar.map(core_bar))
}

/// Step through the host bar-color cycle while delegating behavior to core.
pub(crate) fn step_bar_color(
    bar: Option<BarColor>,
    forward: bool,
    theme_bars: bool,
) -> Option<BarColor> {
    graphite_core::step_bar_color(bar.map(core_bar), forward, theme_bars).map(host_bar)
}

/// Keep the host accent entry point while using the core implementation.
pub(crate) fn accent(tok: &Tokens, focus: Rgb) -> Rgb {
    graphite_core::accent(tok, focus)
}

// ---------------------------------------------------------------------------
// Chrome font

/// IBM Plex Sans (SIL OFL 1.1). License: `assets/fonts/IBMPlexSans-OFL.txt`.
const PLEX_REGULAR: &[u8] = include_bytes!("../assets/fonts/IBMPlexSans-Regular.ttf");
const PLEX_SEMIBOLD: &[u8] = include_bytes!("../assets/fonts/IBMPlexSans-SemiBold.ttf");

/// Plex cap height is 698/1000 em; centring on it keeps labels optically
/// centred in chips.
const CAP_HEIGHT_EM: f32 = 0.698;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Face {
    Regular,
    SemiBold,
    /// Keycaps: the bundled terminal mono face.
    Mono,
}

struct Glyph {
    xmin: i32,
    ymin: i32,
    width: usize,
    height: usize,
    advance: f32,
    coverage: Vec<u8>,
}

struct ChromeFont {
    regular: Font,
    semibold: Font,
    mono: std::sync::Arc<Font>,
    cache: Mutex<HashMap<(Face, char, u32), Arc<Glyph>>>,
}

const GLYPH_CACHE_MAX: usize = 4096;

fn chrome_font() -> Option<&'static ChromeFont> {
    static FONT: OnceLock<Option<ChromeFont>> = OnceLock::new();
    FONT.get_or_init(|| {
        let load = |bytes: &[u8]| Font::from_bytes(bytes, FontSettings::default()).ok();
        // Fontdue indexes every glyph while it parses, so parse the three
        // faces at once. A face whose thread cannot start parses here.
        let (regular, semibold, mono) = std::thread::scope(|scope| {
            let semibold = std::thread::Builder::new()
                .name("chrome-font".into())
                .spawn_scoped(scope, move || load(PLEX_SEMIBOLD));
            // The bundled mono face is shared with the terminal font.
            let mono = std::thread::Builder::new()
                .name("chrome-font".into())
                .spawn_scoped(scope, crate::raster::parse_baked_mono);
            let regular = load(PLEX_REGULAR);
            let semibold = match semibold {
                Ok(thread) => thread.join().ok().flatten(),
                Err(_) => load(PLEX_SEMIBOLD),
            };
            let mono = match mono {
                Ok(thread) => thread.join().ok().flatten(),
                Err(_) => crate::raster::parse_baked_mono(),
            };
            (regular, semibold, mono)
        });
        Some(ChromeFont {
            regular: regular?,
            semibold: semibold?,
            mono: mono?,
            cache: Mutex::new(HashMap::new()),
        })
    })
    .as_ref()
}

/// Parse the bundled chrome faces before the first Graphite window enters the
/// event loop. Fontdue indexes every glyph on construction; leaving this lazy
/// would charge that one-time work to the first layout or paint.
pub(crate) fn preload_chrome_font() {
    let _ = chrome_font();
}

impl ChromeFont {
    fn face(&self, face: Face) -> &Font {
        match face {
            Face::Regular => &self.regular,
            Face::SemiBold => &self.semibold,
            Face::Mono => &self.mono,
        }
    }

    /// True when the face has its own glyph for `ch`. Characters without one
    /// are skipped, so a status symbol cannot draw as a box.
    fn covers(&self, face: Face, ch: char) -> bool {
        self.face(face).has_glyph(ch)
    }

    fn glyph(&self, face: Face, ch: char, px: f32) -> Arc<Glyph> {
        let key = (face, ch, (px * 64.0).round() as u32);
        if let Ok(cache) = self.cache.lock() {
            if let Some(glyph) = cache.get(&key) {
                return Arc::clone(glyph);
            }
        }
        let (metrics, coverage) = self.face(face).rasterize(ch, px);
        let glyph = Arc::new(Glyph {
            xmin: metrics.xmin,
            ymin: metrics.ymin,
            width: metrics.width,
            height: metrics.height,
            advance: metrics.advance_width,
            coverage,
        });
        if let Ok(mut cache) = self.cache.lock() {
            if cache.len() >= GLYPH_CACHE_MAX {
                cache.clear();
            }
            cache.insert(key, Arc::clone(&glyph));
        }
        glyph
    }

    fn kern(&self, face: Face, left: char, right: char, px: f32) -> f32 {
        self.face(face)
            .horizontal_kern(left, right, px)
            .unwrap_or(0.0)
    }
}

/// Advance width of `text` in pixels.
pub(crate) fn text_width(face: Face, px: f32, text: &str) -> f32 {
    let Some(font) = chrome_font() else {
        return 0.0;
    };
    let mut width = 0.0;
    let mut prev = None;
    for ch in text.chars().filter(|ch| font.covers(face, *ch)) {
        if let Some(prev) = prev {
            width += font.kern(face, prev, ch, px);
        }
        width += font.glyph(face, ch, px).advance;
        prev = Some(ch);
    }
    width
}

/// `text` cut to fit `max_w` pixels, ending in `…` when cut.
pub(crate) fn ellipsize(face: Face, px: f32, text: &str, max_w: f32) -> String {
    if text_width(face, px, text) <= max_w {
        return text.to_string();
    }
    let ellipsis = text_width(face, px, "…");
    let mut out = String::new();
    for ch in text.chars() {
        let mut next = out.clone();
        next.push(ch);
        if text_width(face, px, &next) + ellipsis > max_w {
            break;
        }
        out = next;
    }
    let trimmed = out.trim_end().to_string();
    if trimmed.is_empty() {
        String::new()
    } else {
        trimmed + "…"
    }
}

/// Draw `text` with its cap height centred on `center_y`, clipped to
/// `clip_x0..clip_x1`. Returns the pen position after the last glyph.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_text(
    buffer: &mut [u32],
    stride: usize,
    x: f32,
    center_y: f32,
    face: Face,
    px: f32,
    text: &str,
    ink: Rgb,
    clip_x0: usize,
    clip_x1: usize,
) -> f32 {
    let Some(font) = chrome_font() else {
        return x;
    };
    let baseline = (center_y + px * CAP_HEIGHT_EM / 2.0).round();
    let mut pen = x;
    let mut prev = None;
    for ch in text.chars().filter(|ch| font.covers(face, *ch)) {
        if let Some(prev) = prev {
            pen += font.kern(face, prev, ch, px);
        }
        let glyph = font.glyph(face, ch, px);
        let gx = pen.round() as i32 + glyph.xmin;
        let gy = baseline as i32 - glyph.ymin - glyph.height as i32;
        for row in 0..glyph.height {
            for col in 0..glyph.width {
                let cover = glyph.coverage[row * glyph.width + col];
                if cover == 0 {
                    continue;
                }
                let px_x = gx + col as i32;
                let px_y = gy + row as i32;
                if px_x < clip_x0 as i32 || px_x >= clip_x1 as i32 {
                    continue;
                }
                blend(buffer, stride, px_x, px_y, ink, f32::from(cover) / 255.0);
            }
        }
        pen += glyph.advance;
        prev = Some(ch);
    }
    pen
}

// ---------------------------------------------------------------------------
// Shapes

pub(crate) type Rect = graphite_core::Rect;

trait RectPaintExt {
    fn center_y(self) -> f32;
    fn inset(self, by: usize) -> Self;
}

impl RectPaintExt for Rect {
    fn center_y(self) -> f32 {
        self.y as f32 + self.h as f32 / 2.0
    }

    fn inset(self, by: usize) -> Self {
        Self::new(
            self.x + by,
            self.y + by,
            self.w.saturating_sub(by * 2),
            self.h.saturating_sub(by * 2),
        )
    }
}

/// Blend `ink` over one pixel at `coverage` (0..1). Alpha only rises, so
/// anti-aliased edges never punch holes in a translucent bar.
fn blend(buffer: &mut [u32], stride: usize, x: i32, y: i32, ink: Rgb, coverage: f32) {
    if x < 0 || y < 0 || coverage <= 0.0 || x as usize >= stride {
        return;
    }
    let Some(idx) = (y as usize)
        .checked_mul(stride)
        .and_then(|row| row.checked_add(x as usize))
    else {
        return;
    };
    let Some(dst) = buffer.get_mut(idx) else {
        return;
    };
    let a = coverage.min(1.0);
    let under = unpack_rgb(*dst);
    let mix = |f: u8, d: u8| (f32::from(f) * a + f32::from(d) * (1.0 - a)).round() as u8;
    let cover = (a * 255.0).round() as u8;
    *dst = pack_argb(
        raise_alpha(alpha_of(*dst), cover),
        [
            mix(ink[0], under[0]),
            mix(ink[1], under[1]),
            mix(ink[2], under[2]),
        ],
    );
}

fn set(buffer: &mut [u32], stride: usize, x: usize, y: usize, color: u32) {
    if x >= stride {
        return;
    }
    if let Some(dst) = y
        .checked_mul(stride)
        .and_then(|row| row.checked_add(x))
        .and_then(|idx| buffer.get_mut(idx))
    {
        *dst = color;
    }
}

/// Fill a rectangle with anti-aliased round corners. Interior pixels take
/// `alpha`; edge pixels blend.
pub(crate) fn fill_round_rect(
    buffer: &mut [u32],
    stride: usize,
    rect: Rect,
    radius: f32,
    fill: Rgb,
    alpha: u8,
) {
    if rect.w == 0 || rect.h == 0 {
        return;
    }
    let r = radius
        .min(rect.w as f32 / 2.0)
        .min(rect.h as f32 / 2.0)
        .max(0.0);
    let color = pack_argb(alpha, fill);
    let (x0, y0) = (rect.x as f32, rect.y as f32);
    let (x1, y1) = (x0 + rect.w as f32, y0 + rect.h as f32);
    for py in rect.y..rect.y + rect.h {
        let cy = py as f32 + 0.5;
        for px in rect.x..rect.x + rect.w {
            let cx = px as f32 + 0.5;
            let corner_x = if cx < x0 + r {
                Some(x0 + r)
            } else if cx > x1 - r {
                Some(x1 - r)
            } else {
                None
            };
            let corner_y = if cy < y0 + r {
                Some(y0 + r)
            } else if cy > y1 - r {
                Some(y1 - r)
            } else {
                None
            };
            let coverage = match (corner_x, corner_y) {
                (Some(ox), Some(oy)) => {
                    let d = ((cx - ox).powi(2) + (cy - oy).powi(2)).sqrt();
                    (r - d + 0.5).clamp(0.0, 1.0)
                }
                _ => 1.0,
            };
            if coverage >= 1.0 {
                set(buffer, stride, px, py, color);
            } else if coverage > 0.0 {
                blend(buffer, stride, px as i32, py as i32, fill, coverage);
            }
        }
    }
}

/// A round rectangle with a 1-pixel `line` border around `fill`.
pub(crate) fn outlined_round_rect(
    buffer: &mut [u32],
    stride: usize,
    rect: Rect,
    radius: f32,
    line: Rgb,
    fill: Rgb,
) {
    fill_round_rect(buffer, stride, rect, radius, line, 0xff);
    fill_round_rect(
        buffer,
        stride,
        rect.inset(1),
        (radius - 1.0).max(0.0),
        fill,
        0xff,
    );
}

/// Anti-aliased disc (status dot).
fn fill_circle(buffer: &mut [u32], stride: usize, cx: f32, cy: f32, r: f32, ink: Rgb) {
    shade(
        buffer,
        stride,
        cx - r - 1.0,
        cy - r - 1.0,
        cx + r + 1.0,
        cy + r + 1.0,
        ink,
        |x, y| {
            let d = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
            (r - d + 0.5).clamp(0.0, 1.0)
        },
    );
}

/// Anti-aliased ring of `width` centred on radius `r`.
fn stroke_circle(
    buffer: &mut [u32],
    stride: usize,
    cx: f32,
    cy: f32,
    r: f32,
    width: f32,
    ink: Rgb,
) {
    let reach = r + width;
    shade(
        buffer,
        stride,
        cx - reach,
        cy - reach,
        cx + reach,
        cy + reach,
        ink,
        |x, y| {
            let d = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
            (width / 2.0 - (d - r).abs() + 0.5).clamp(0.0, 1.0)
        },
    );
}

/// Anti-aliased line segment with round caps.
#[allow(clippy::too_many_arguments)]
fn stroke_line(
    buffer: &mut [u32],
    stride: usize,
    ax: f32,
    ay: f32,
    bx: f32,
    by: f32,
    width: f32,
    ink: Rgb,
) {
    let half = width / 2.0;
    let (dx, dy) = (bx - ax, by - ay);
    let len2 = (dx * dx + dy * dy).max(f32::EPSILON);
    shade(
        buffer,
        stride,
        ax.min(bx) - width,
        ay.min(by) - width,
        ax.max(bx) + width,
        ay.max(by) + width,
        ink,
        |x, y| {
            let t = (((x - ax) * dx + (y - ay) * dy) / len2).clamp(0.0, 1.0);
            let (nx, ny) = (ax + t * dx, ay + t * dy);
            let d = ((x - nx).powi(2) + (y - ny).powi(2)).sqrt();
            (half - d + 0.5).clamp(0.0, 1.0)
        },
    );
}

/// Run `coverage` at every pixel centre inside a float box and blend.
#[allow(clippy::too_many_arguments)]
fn shade(
    buffer: &mut [u32],
    stride: usize,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    ink: Rgb,
    coverage: impl Fn(f32, f32) -> f32,
) {
    let (px0, py0) = (x0.floor().max(0.0) as i32, y0.floor().max(0.0) as i32);
    let (px1, py1) = (x1.ceil() as i32, y1.ceil() as i32);
    for py in py0..py1 {
        for px in px0..px1 {
            let c = coverage(px as f32 + 0.5, py as f32 + 0.5);
            if c > 0.0 {
                blend(buffer, stride, px, py, ink, c);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tabs bar

pub(crate) type Dot = graphite_core::Dot;
pub(crate) type TabText = graphite_core::TabText;
pub(crate) type TabSlot = graphite_core::TabSlot;
pub(crate) type BarLayout = graphite_core::BarLayout;
pub(crate) type DropTarget = graphite_core::DropTarget;
pub(crate) type PaneStatus = graphite_core::PaneStatus;
pub(crate) type RingSweep = graphite_core::RingSweep;

/// Text metrics backed by the host's cached fontdue faces.
struct ChromeMetrics;

impl graphite_core::TextMetrics for ChromeMetrics {
    fn width(&self, face: graphite_core::Face, px: f32, text: &str) -> f32 {
        let face = match face {
            graphite_core::Face::Regular => Face::Regular,
            graphite_core::Face::SemiBold => Face::SemiBold,
            graphite_core::Face::Mono => Face::Mono,
        };
        text_width(face, px, text)
    }
}

pub(crate) use graphite_core::{LegendPaint, LegendRun};

/// Pack the Ctrl+Shift legend runs with the renderer-independent core model.
pub(crate) fn legend_pack(
    chrome: ChromeGeom,
    runs: &[LegendRun],
    width: usize,
    bottom: usize,
    rows: usize,
) -> LegendPaint {
    graphite_core::legend_keys(
        &ChromeMetrics,
        chrome.scale_milli,
        runs,
        width,
        bottom,
        rows,
    )
}

/// Lay out the tabs bar using the renderer-independent core model, shifting
/// `Run a command` left when there is room for the Settings gear button beside it.
pub(crate) fn bar_layout(
    chrome: ChromeGeom,
    width: usize,
    y: usize,
    space_label: &str,
    tabs: &[TabText],
    chord: &str,
) -> BarLayout {
    let metrics = ChromeMetrics;
    let mut layout = graphite_core::bar_layout(
        &metrics,
        chrome.scale_milli,
        width,
        y,
        space_label,
        tabs,
        chord,
    );
    if let Some(field) = layout.command {
        let gear_w = field.h;
        let gap = (field.h / 5).max(4);
        let shift = gear_w.saturating_add(gap);
        if field.x
            >= layout
                .plus
                .right()
                .saturating_add(shift)
                .saturating_add(gap)
        {
            layout.command = Some(Rect::new(field.x - shift, field.y, field.w, field.h));
        }
    }
    layout
}

/// Bounds of the Graphite top-bar Settings gear button beside `Run a command`.
pub(crate) fn bar_settings_rect(layout: &BarLayout) -> Option<Rect> {
    let field = layout.command?;
    let gear_w = field.h;
    let gap = (field.h / 5).max(4);
    let x = field.right().saturating_add(gap);
    if x.saturating_add(gear_w) <= layout.bar.right() {
        Some(Rect::new(x, field.y, gear_w, field.h))
    } else {
        None
    }
}

pub(crate) fn shift_bar(layout: BarLayout, dx: usize) -> BarLayout {
    graphite_core::shift_bar(layout, dx)
}

pub(crate) fn bar_hit(
    layout: &BarLayout,
    px: usize,
    py: usize,
    reserve_end: bool,
) -> Option<StripHit> {
    if bar_settings_rect(layout).is_some_and(|gear| gear.contains(px, py)) {
        return Some(StripHit::Settings);
    }
    graphite_core::bar_hit(layout, px, py, reserve_end).map(|hit| match hit {
        graphite_core::BarHit::SpaceMenu => StripHit::SpaceMenu,
        graphite_core::BarHit::Tab { index, close } => StripHit::Tab { index, close },
        graphite_core::BarHit::NewTab => StripHit::NewTab,
        graphite_core::BarHit::Command => StripHit::Command,
        graphite_core::BarHit::EmptyEnd => StripHit::EmptyEnd,
    })
}

/// Resolve a core drop target to its host-independent highlight rectangle.
pub(crate) fn drop_target_rect(layout: &BarLayout, target: DropTarget) -> Option<Rect> {
    graphite_core::drop_target_rect(layout, target)
}

/// Inputs for one tabs-bar paint.
pub(crate) struct BarPaint<'a> {
    pub layout: &'a BarLayout,
    pub chrome: ChromeGeom,
    pub tok: &'a Tokens,
    pub accent: Rgb,
    pub hover: Option<StripHit>,
    pub drop_target: Option<DropTarget>,
    /// `chrome_opacity` for the bar ground; chips, text, and dots stay opaque.
    pub bar_alpha: u8,
    /// Inline rename: tab index, buffer, select-all.
    pub editing: Option<(usize, &'a str, bool)>,
}

pub(crate) fn paint_tabs_bar(buffer: &mut [u32], stride: usize, paint: &BarPaint<'_>) {
    let layout = paint.layout;
    let tok = paint.tok;
    let chrome = paint.chrome;
    let s = |d: f32| d * chrome.scale_milli as f32 / 1000.0;
    let p = |d: f32| chrome.px(d);
    let bar = layout.bar;
    if bar.w == 0 || bar.h == 0 {
        return;
    }
    // Ground and bottom hairline.
    let ground = pack_argb(paint.bar_alpha, tok.bar);
    for y in bar.y..bar.y + bar.h.saturating_sub(1) {
        for x in bar.x..bar.right().min(stride) {
            set(buffer, stride, x, y, ground);
        }
    }
    let line = pack_argb(paint.bar_alpha.max(0xff / 2), tok.bar_line);
    for x in bar.x..bar.right().min(stride) {
        set(buffer, stride, x, bar.y + bar.h - 1, line);
    }

    // Space dropdown.
    let dd = layout.dropdown;
    if paint.hover == Some(StripHit::SpaceMenu) {
        fill_round_rect(buffer, stride, dd, s(CHIP_RADIUS), tok.tab_hover, 0xff);
    }
    let icon_x = dd.x as f32 + s(10.0);
    grid_icon(
        buffer,
        stride,
        icon_x,
        dd.center_y(),
        s(ICON),
        s(STROKE),
        tok.muted,
    );
    let text_x = icon_x + s(ICON) + s(INNER_GAP);
    let end = draw_text(
        buffer,
        stride,
        text_x,
        dd.center_y(),
        Face::SemiBold,
        s(TAB_TEXT),
        &layout.space_label,
        tok.text,
        dd.x,
        dd.right(),
    );
    chevron_down(
        buffer,
        stride,
        end + s(INNER_GAP),
        dd.center_y(),
        s(10.0),
        s(STROKE),
        tok.muted,
    );

    // Divider.
    let div_h = p(18.0);
    let div_y = bar.y + (bar.h.saturating_sub(div_h)) / 2;
    for y in div_y..div_y + div_h {
        set(
            buffer,
            stride,
            layout.divider_x,
            y,
            pack_argb(0xff, tok.divider),
        );
    }

    // Tabs.
    for (index, tab) in layout.tabs.iter().enumerate() {
        paint_tab(buffer, stride, paint, index, tab);
    }

    // `+`.
    let plus = layout.plus;
    if paint.hover == Some(StripHit::NewTab) {
        fill_round_rect(buffer, stride, plus, s(CHIP_RADIUS), tok.tab_hover, 0xff);
    }
    let (cx, cy) = (plus.x as f32 + plus.w as f32 / 2.0, plus.center_y());
    let arm = s(6.0);
    stroke_line(
        buffer,
        stride,
        cx - arm,
        cy,
        cx + arm,
        cy,
        s(1.5),
        tok.tab_text,
    );
    stroke_line(
        buffer,
        stride,
        cx,
        cy - arm,
        cx,
        cy + arm,
        s(1.5),
        tok.tab_text,
    );

    // `Run a command`.
    if let Some(field) = layout.command {
        let fill = if paint.hover == Some(StripHit::Command) {
            tok.tab_hover
        } else {
            tok.field
        };
        outlined_round_rect(buffer, stride, field, s(CHIP_RADIUS), tok.field_line, fill);
        let icon_cx = field.x as f32 + s(10.0) + s(6.5);
        search_icon(
            buffer,
            stride,
            icon_cx,
            field.center_y(),
            s(13.0),
            s(1.5),
            tok.muted,
        );
        let key_px = s(KEY_TEXT);
        let key_w =
            (text_width(Face::Mono, key_px, &layout.chord) + 2.0 * s(KEY_PAD_X)).ceil() as usize;
        let key_h = p(KEY_H);
        let key = Rect::new(
            field.right().saturating_sub(p(8.0) + key_w),
            field.y + field.h.saturating_sub(key_h) / 2,
            key_w,
            key_h,
        );
        draw_text(
            buffer,
            stride,
            icon_cx + s(6.5) + s(10.0),
            field.center_y(),
            Face::Regular,
            s(CMD_TEXT),
            "Run a command",
            tok.muted,
            field.x,
            key.x.saturating_sub(p(4.0)),
        );
        if !layout.chord.is_empty() && key.x > field.x {
            outlined_round_rect(buffer, stride, key, s(4.0), tok.key_line, tok.key);
            draw_text(
                buffer,
                stride,
                key.x as f32 + s(KEY_PAD_X),
                key.center_y(),
                Face::Mono,
                key_px,
                &layout.chord,
                tok.key_text,
                key.x,
                key.right(),
            );
        }
    }

    // Settings gear button beside `Run a command`.
    if let Some(gear) = bar_settings_rect(layout) {
        let hovered = paint.hover == Some(StripHit::Settings);
        let fill = if hovered { tok.tab_hover } else { tok.field };
        outlined_round_rect(buffer, stride, gear, s(CHIP_RADIUS), tok.field_line, fill);
        let ink = if hovered { tok.tab_text } else { tok.muted };
        settings_gear_icon(
            buffer,
            stride,
            gear.x as f32 + gear.w as f32 / 2.0,
            gear.center_y(),
            s(14.0),
            s(1.5),
            ink,
        );
    }

    // Drop highlight for a pane-header drag (issue #109): a dashed
    // "New tab" slot past `+`, where the bar_hit EmptyEnd region starts.
    if paint.drop_target == Some(DropTarget::NewTab) {
        if let Some(target) = drop_target_rect(layout, DropTarget::NewTab) {
            if target.w >= p(24.0) && target.h >= p(12.0) {
                paint_dashed_round_rect(
                    buffer,
                    stride,
                    target,
                    s(CHIP_RADIUS),
                    s(6.0),
                    s(4.0),
                    s(1.5),
                    paint.accent,
                );
                let label = ellipsize(
                    Face::Regular,
                    s(TAB_TEXT),
                    "New tab",
                    target.w as f32 - 2.0 * s(CHIP_PAD_X),
                );
                draw_text(
                    buffer,
                    stride,
                    target.x as f32 + s(CHIP_PAD_X),
                    target.center_y(),
                    Face::Regular,
                    s(TAB_TEXT),
                    &label,
                    tok.tab_text,
                    target.x,
                    target.right(),
                );
            }
        }
    }
}

fn paint_tab(buffer: &mut [u32], stride: usize, paint: &BarPaint<'_>, index: usize, tab: &TabSlot) {
    let tok = paint.tok;
    let chrome = paint.chrome;
    let s = |d: f32| d * chrome.scale_milli as f32 / 1000.0;
    let p = |d: f32| chrome.px(d);
    let chip = tab.chip;
    let editing = paint
        .editing
        .filter(|(at, _, _)| *at == index)
        .map(|(_, text, all)| (text, all));
    let hovered = matches!(paint.hover, Some(StripHit::Tab { index: at, .. }) if at == index);
    let close_hover = paint.hover == Some(StripHit::Tab { index, close: true });
    if editing.is_some() {
        outlined_round_rect(
            buffer,
            stride,
            chip,
            s(CHIP_RADIUS),
            paint.accent,
            tok.tab_active,
        );
    } else if tab.selected {
        match tok.tab_active_line {
            Some(line) => {
                outlined_round_rect(buffer, stride, chip, s(CHIP_RADIUS), line, tok.tab_active)
            }
            None => fill_round_rect(buffer, stride, chip, s(CHIP_RADIUS), tok.tab_active, 0xff),
        }
    } else if hovered {
        fill_round_rect(buffer, stride, chip, s(CHIP_RADIUS), tok.tab_hover, 0xff);
    }
    let cy = chip.center_y();
    let mut x = chip.x as f32 + s(CHIP_PAD_X);
    let dot_r = s(DOT) / 2.0;
    match tab.dot {
        Dot::Idle => stroke_circle(
            buffer,
            stride,
            x + dot_r,
            cy,
            dot_r - s(0.75),
            s(1.5),
            tok.idle,
        ),
        Dot::Working => fill_circle(buffer, stride, x + dot_r, cy, dot_r, tok.working),
        Dot::Unseen => fill_circle(buffer, stride, x + dot_r, cy, dot_r, tok.unseen),
        Dot::Attention => fill_circle(buffer, stride, x + dot_r, cy, dot_r, tok.attention),
    }
    x += s(DOT) + s(INNER_GAP);
    let clip_end = tab.close.x;
    if let Some((text, select_all)) = editing {
        let w = text_width(Face::Regular, s(TAB_TEXT), text);
        if select_all {
            let sel = Rect::new(
                x.floor() as usize,
                chip.y + p(6.0),
                w.ceil() as usize,
                chip.h.saturating_sub(p(12.0)),
            );
            fill_round_rect(buffer, stride, sel, s(2.0), paint.accent, 0xff);
        }
        let ink = if select_all {
            crate::raster::contrast_ink(paint.accent)
        } else {
            tok.text_strong
        };
        let end = draw_text(
            buffer,
            stride,
            x,
            cy,
            Face::Regular,
            s(TAB_TEXT),
            text,
            ink,
            chip.x,
            clip_end,
        );
        if !select_all {
            let caret_x = end.round() as usize + 1;
            for y in chip.y + p(8.0)..chip.y + chip.h.saturating_sub(p(8.0)) {
                set(buffer, stride, caret_x, y, pack_argb(0xff, tok.text_strong));
            }
        }
        return;
    }
    let ink = if tab.selected {
        tok.text_strong
    } else {
        tok.tab_text
    };
    x = draw_text(
        buffer,
        stride,
        x,
        cy,
        Face::Regular,
        s(TAB_TEXT),
        &tab.label,
        ink,
        chip.x,
        clip_end,
    );
    if let Some(meta) = &tab.meta {
        x = draw_text(
            buffer,
            stride,
            x + s(INNER_GAP),
            cy,
            Face::Regular,
            s(META_TEXT),
            meta,
            tok.muted,
            chip.x,
            clip_end,
        );
    }
    if tab.attention {
        let pill_w = (graphite_core::TextMetrics::width(
            &ChromeMetrics,
            graphite_core::Face::SemiBold,
            s(PILL_TEXT),
            "needs you",
        ) + 2.0 * s(PILL_PAD_X))
        .ceil() as usize;
        let pill_h = p(PILL_H);
        let pill = Rect::new(
            (x + s(INNER_GAP)).round() as usize,
            chip.y + chip.h.saturating_sub(pill_h) / 2,
            pill_w,
            pill_h,
        );
        if pill.right() <= clip_end {
            fill_round_rect(
                buffer,
                stride,
                pill,
                pill_h as f32 / 2.0,
                tok.attention,
                0xff,
            );
            draw_text(
                buffer,
                stride,
                pill.x as f32 + s(PILL_PAD_X),
                pill.center_y(),
                Face::SemiBold,
                s(PILL_TEXT),
                "needs you",
                tok.on_attention,
                pill.x,
                pill.right(),
            );
        }
    }
    if hovered {
        let close = tab.close;
        let (ccx, ccy) = (close.x as f32 + close.w as f32 / 2.0, close.center_y());
        if close_hover {
            fill_circle(
                buffer,
                stride,
                ccx,
                ccy,
                s(8.0),
                mix_rgb(tok.tab_active, tok.text, 40),
            );
        }
        let arm = s(3.5);
        let ink = if close_hover {
            tok.text_strong
        } else {
            tok.muted
        };
        stroke_line(
            buffer,
            stride,
            ccx - arm,
            ccy - arm,
            ccx + arm,
            ccy + arm,
            s(1.4),
            ink,
        );
        stroke_line(
            buffer,
            stride,
            ccx + arm,
            ccy - arm,
            ccx - arm,
            ccy + arm,
            s(1.4),
            ink,
        );
    }
    if tab.selected {
        let inset = p(UNDERLINE_INSET);
        let under = Rect::new(
            chip.x + inset,
            paint.layout.bar.y + paint.layout.bar.h - p(UNDERLINE_H),
            chip.w.saturating_sub(inset * 2),
            p(UNDERLINE_H),
        );
        fill_round_rect(buffer, stride, under, s(1.0), paint.accent, 0xff);
    }
    // Drop highlight for a pane-header drag (issue #109): the tab that
    // would receive the pane gets the accent outline.
    if paint.drop_target == Some(DropTarget::Tab(index)) {
        stroke_round_rect(
            buffer,
            stride,
            chip.x as f32 - 1.0,
            chip.y as f32 - 1.0,
            chip.right() as f32 + 1.0,
            (chip.y + chip.h) as f32 + 1.0,
            s(CHIP_RADIUS) + 1.0,
            s(2.0),
            paint.accent,
        );
    }
}

fn grid_icon(buffer: &mut [u32], stride: usize, x: f32, cy: f32, size: f32, width: f32, ink: Rgb) {
    let cell = size * 4.5 / 14.0;
    let y = cy - size / 2.0;
    for (ox, oy) in [(1.5, 1.5), (8.0, 1.5), (1.5, 8.0), (8.0, 8.0)] {
        let (rx, ry) = (x + size * ox / 14.0, y + size * oy / 14.0);
        stroke_line(buffer, stride, rx, ry, rx + cell, ry, width, ink);
        stroke_line(
            buffer,
            stride,
            rx + cell,
            ry,
            rx + cell,
            ry + cell,
            width,
            ink,
        );
        stroke_line(
            buffer,
            stride,
            rx + cell,
            ry + cell,
            rx,
            ry + cell,
            width,
            ink,
        );
        stroke_line(buffer, stride, rx, ry + cell, rx, ry, width, ink);
    }
}

fn chevron_down(
    buffer: &mut [u32],
    stride: usize,
    x: f32,
    cy: f32,
    size: f32,
    width: f32,
    ink: Rgb,
) {
    let (a, b, c) = (size * 0.2, size * 0.5, size * 0.8);
    let top = cy - size * 0.1;
    stroke_line(
        buffer,
        stride,
        x + a,
        top - size * 0.1,
        x + b,
        top + size * 0.2,
        width,
        ink,
    );
    stroke_line(
        buffer,
        stride,
        x + b,
        top + size * 0.2,
        x + c,
        top - size * 0.1,
        width,
        ink,
    );
}

fn search_icon(
    buffer: &mut [u32],
    stride: usize,
    cx: f32,
    cy: f32,
    size: f32,
    width: f32,
    ink: Rgb,
) {
    let r = size * 4.0 / 13.0;
    let (ox, oy) = (cx - size * 1.0 / 13.0, cy - size * 1.0 / 13.0);
    stroke_circle(buffer, stride, ox, oy, r, width, ink);
    let start = r * 0.75;
    stroke_line(
        buffer,
        stride,
        ox + start,
        oy + start,
        ox + size * 6.5 / 13.0,
        oy + size * 6.5 / 13.0,
        width,
        ink,
    );
}

fn settings_gear_icon(
    buffer: &mut [u32],
    stride: usize,
    cx: f32,
    cy: f32,
    size: f32,
    width: f32,
    ink: Rgb,
) {
    let outer_r = size * 0.34;
    let inner_r = size * 0.14;
    stroke_circle(buffer, stride, cx, cy, outer_r, width, ink);
    stroke_circle(buffer, stride, cx, cy, inner_r, width * 0.85, ink);
    let tooth_start = size * 0.36;
    let tooth_end = size * 0.52;
    let tooth_w = (width * 1.15).max(1.25);
    for i in 0..8 {
        let angle = (i as f32) * std::f32::consts::FRAC_PI_4;
        let (sin, cos) = angle.sin_cos();
        stroke_line(
            buffer,
            stride,
            cx + cos * tooth_start,
            cy + sin * tooth_start,
            cx + cos * tooth_end,
            cy + sin * tooth_end,
            tooth_w,
            ink,
        );
    }
}

// ---------------------------------------------------------------------------
// Rounded outlines

/// Signed distance from a pixel centre to a rounded rectangle's edge
/// (negative inside).
fn round_rect_sd(x: f32, y: f32, x0: f32, y0: f32, x1: f32, y1: f32, r: f32) -> f32 {
    let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
    let (bx, by) = ((x1 - x0) / 2.0 - r, (y1 - y0) / 2.0 - r);
    let (qx, qy) = ((x - cx).abs() - bx, (y - cy).abs() - by);
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    outside + qx.max(qy).min(0.0) - r
}

/// Anti-aliased `width`-pixel band just inside a rounded rectangle's edge.
/// Only the edge strips are visited, so cost scales with the perimeter.
#[allow(clippy::too_many_arguments)]
pub(crate) fn stroke_round_rect(
    buffer: &mut [u32],
    stride: usize,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    radius: f32,
    width: f32,
    ink: Rgb,
) {
    if x1 - x0 < 2.0 || y1 - y0 < 2.0 {
        return;
    }
    let r = radius.min((x1 - x0) / 2.0).min((y1 - y0) / 2.0);
    let coverage = |x: f32, y: f32| {
        let sd = round_rect_sd(x, y, x0, y0, x1, y1, r);
        (0.5 - sd).min(sd + width + 0.5).clamp(0.0, 1.0)
    };
    let reach = r + width + 1.0;
    // Top and bottom bands (corners included), then the straight sides.
    shade(
        buffer,
        stride,
        x0 - 1.0,
        y0 - 1.0,
        x1 + 1.0,
        y0 + reach,
        ink,
        coverage,
    );
    shade(
        buffer,
        stride,
        x0 - 1.0,
        y1 - reach,
        x1 + 1.0,
        y1 + 1.0,
        ink,
        coverage,
    );
    shade(
        buffer,
        stride,
        x0 - 1.0,
        y0 + reach,
        x0 + width + 1.0,
        y1 - reach,
        ink,
        coverage,
    );
    shade(
        buffer,
        stride,
        x1 - width - 1.0,
        y0 + reach,
        x1 + 1.0,
        y1 - reach,
        ink,
        coverage,
    );
}

/// Dashed rounded-rectangle stroke for drag slots and drop targets
/// (issue #109). Dashes run along the straight edges; corners stay open.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_dashed_round_rect(
    buffer: &mut [u32],
    stride: usize,
    rect: Rect,
    radius: f32,
    dash: f32,
    gap: f32,
    width: f32,
    ink: Rgb,
) {
    if rect.w < 4 || rect.h < 4 || dash <= 0.0 {
        return;
    }
    let r = radius.min(rect.w as f32 / 2.0).min(rect.h as f32 / 2.0);
    let (x0, y0) = (rect.x as f32, rect.y as f32);
    let (x1, y1) = (rect.right() as f32, (rect.y + rect.h) as f32);
    let step = dash + gap.max(1.0);
    let mut run = |ax: f32, ay: f32, bx: f32, by: f32| {
        let len = (bx - ax).hypot(by - ay);
        if len <= 0.0 {
            return;
        }
        let mut t = 0.0;
        while t < len {
            let e = (t + dash).min(len);
            stroke_line(
                buffer,
                stride,
                ax + (bx - ax) * t / len,
                ay + (by - ay) * t / len,
                ax + (bx - ax) * e / len,
                ay + (by - ay) * e / len,
                width,
                ink,
            );
            t += step;
        }
    };
    let c = (width / 2.0).max(0.5);
    run(x0 + r, y0 + c, x1 - r, y0 + c);
    run(x0 + r, y1 - c, x1 - r, y1 - c);
    run(x0 + c, y0 + r, x0 + c, y1 - r);
    run(x1 - c, y0 + r, x1 - c, y1 - r);
}

fn paint_header_dot(
    buffer: &mut [u32],
    stride: usize,
    chrome: ChromeGeom,
    cx: f32,
    cy: f32,
    dot: Dot,
    tok: &Tokens,
) {
    let s = |d: f32| d * chrome.scale_milli as f32 / 1000.0;
    let dot_r = s(HEADER_DOT) / 2.0;
    match dot {
        Dot::Idle => stroke_circle(buffer, stride, cx, cy, dot_r - s(0.6), s(1.2), tok.idle),
        Dot::Working => fill_circle(buffer, stride, cx, cy, dot_r, tok.working),
        Dot::Unseen => fill_circle(buffer, stride, cx, cy, dot_r, tok.unseen),
        Dot::Attention => fill_circle(buffer, stride, cx, cy, dot_r, tok.attention),
    }
}

/// Dot-and-name handle zone inside a pane header, shared by hover hit
/// testing and the hover fill (issue #109). `focus_row` must match the
/// face rule in `paint_pane_chrome` so the zone ends where the name does.
pub(crate) fn pane_handle_rect(
    chrome: ChromeGeom,
    slot: Rect,
    name: &str,
    status: PaneStatus,
    focus_row: bool,
) -> Option<Rect> {
    graphite_core::pane_handle_rect(
        &ChromeMetrics,
        chrome.scale_milli,
        slot,
        name,
        status,
        focus_row,
    )
}

/// Drag chip for a header drag: the dot and name on a lifted chip centered
/// at the pointer (issue #109). Clamped into the buffer; returns its rect.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_drag_chip(
    buffer: &mut [u32],
    stride: usize,
    chrome: ChromeGeom,
    tok: &Tokens,
    dot: Dot,
    name: &str,
    cx: usize,
    cy: usize,
) -> Rect {
    let s = |d: f32| d * chrome.scale_milli as f32 / 1000.0;
    let p = |d: f32| chrome.px(d);
    let px = s(HEADER_TEXT);
    let shown = ellipsize(Face::Regular, px, name, s(200.0));
    let w = (s(HEADER_PAD_X)
        + s(HEADER_DOT)
        + s(INNER_GAP)
        + text_width(Face::Regular, px, &shown)
        + s(HEADER_PAD_X))
    .ceil() as usize;
    let h = p(PANE_HEADER_H).max(8);
    let height = buffer.len() / stride.max(1);
    let x = cx.saturating_sub(w / 2).min(stride.saturating_sub(w));
    let y = cy.saturating_sub(h / 2).min(height.saturating_sub(h));
    let chip = Rect::new(x, y, w.min(stride), h.min(height));
    if chip.w < 8 || chip.h < 8 {
        return chip;
    }
    outlined_round_rect(
        buffer,
        stride,
        chip,
        s(CHIP_RADIUS),
        tok.hairline,
        tok.tab_active,
    );
    let cy_f = chip.center_y();
    let mut x = chip.x as f32 + s(HEADER_PAD_X);
    paint_header_dot(
        buffer,
        stride,
        chrome,
        x + s(HEADER_DOT) / 2.0,
        cy_f,
        dot,
        tok,
    );
    x += s(HEADER_DOT) + s(INNER_GAP);
    draw_text(
        buffer,
        stride,
        x,
        cy_f,
        Face::Regular,
        px,
        &shown,
        tok.text_strong,
        chip.x,
        chip.right(),
    );
    chip
}

// ---------------------------------------------------------------------------
// Panes

/// One pane title row.
pub(crate) struct PaneHeader<'a> {
    pub name: &'a str,
    pub meta: Option<&'a str>,
    pub dot: Dot,
    pub status: PaneStatus,
    pub focused: bool,
    /// The header handle (dot and name) is hovered: fill behind it and
    /// outline the pane (issue #109).
    pub handle_hover: bool,
    /// The pane floats over its tile: a Dock button sits at the right of the
    /// title row ([`pane_dock_rect`]).
    pub dock: bool,
}

/// The label on a floating pane's Dock button.
pub(crate) const DOCK_LABEL: &str = "Dock";

/// Where a floating pane's Dock button sits in its title row, for painting
/// and hit-testing alike. None when the pane is too narrow for it.
pub(crate) fn pane_dock_rect(chrome: ChromeGeom, slot: Rect) -> Option<Rect> {
    let s = |d: f32| d * chrome.scale_milli as f32 / 1000.0;
    let head_h = chrome.px(PANE_HEADER_H).min(slot.h);
    let w =
        (text_width(Face::SemiBold, s(HEADER_TEXT), DOCK_LABEL) + s(10.0) * 2.0).ceil() as usize;
    let h = head_h.saturating_sub(chrome.px(8.0));
    if h == 0 || slot.w < w + chrome.px(120.0) {
        return None;
    }
    let x = slot.right().saturating_sub(chrome.px(HEADER_PAD_X) / 2 + w);
    let y = slot.y + head_h.saturating_sub(h) / 2;
    Some(Rect::new(x, y, w, h))
}

// ---------------------------------------------------------------------------
// Light-cycle sweep (issue #111)

/// Paint the first `traced` samples as a 2 px accent trail with the 3 px
/// head box at the leading edge (`head = false` leaves the trail only).
/// Trail and head hug the ring band, inside the 7 px `BorderUnderlay`
/// strips the classic sweep budgets.
pub(crate) fn paint_ring_sweep(
    sweep: &RingSweep,
    buffer: &mut [u32],
    stride: usize,
    traced: usize,
    ink: Rgb,
    head_ink: Rgb,
    head: bool,
) {
    let n = traced.min(sweep.samples.len());
    for &(sx, sy) in &sweep.samples[..n] {
        stamp_disc(buffer, stride, sx, sy, ink);
    }
    if head {
        if let Some(&(hx, hy)) = sweep.samples[..n].last() {
            let (cx, cy) = (hx.round() as i32, hy.round() as i32);
            for dy in -1..=1 {
                for dx in -1..=1 {
                    blend(buffer, stride, cx + dx, cy + dy, head_ink, 1.0);
                }
            }
        }
    }
}

/// 2 px trail stamp: full cover within half a pixel, gone by 1.5 px.
fn stamp_disc(buffer: &mut [u32], stride: usize, cx: f32, cy: f32, ink: Rgb) {
    for py in (cy as i32 - 2)..=(cy as i32 + 2) {
        for px in (cx as i32 - 2)..=(cx as i32 + 2) {
            let d = ((px as f32 + 0.5 - cx).powi(2) + (py as f32 + 0.5 - cy).powi(2)).sqrt();
            let cover = (1.5 - d).clamp(0.0, 1.0);
            if cover > 0.0 {
                blend(buffer, stride, px, py, ink, cover);
            }
        }
    }
}

/// The pane slot as a rounded card: `ground` fills the corners, `surface`
/// the inside. Run before the terminal rows are painted.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_pane_surface(
    buffer: &mut [u32],
    stride: usize,
    chrome: ChromeGeom,
    slot: Rect,
    ground: Rgb,
    ground_alpha: u8,
    surface: Rgb,
    surface_alpha: u8,
) {
    let r = chrome.px(PANE_RADIUS);
    let ground_px = pack_argb(ground_alpha, ground);
    // Only the corner squares can show ground; the rest is the card.
    for (cx, cy) in [
        (slot.x, slot.y),
        (slot.right().saturating_sub(r), slot.y),
        (slot.x, (slot.y + slot.h).saturating_sub(r)),
        (
            slot.right().saturating_sub(r),
            (slot.y + slot.h).saturating_sub(r),
        ),
    ] {
        for y in cy..cy + r {
            for x in cx..cx + r {
                set(buffer, stride, x, y, ground_px);
            }
        }
    }
    fill_round_rect(buffer, stride, slot, r as f32, surface, surface_alpha);
}

/// Title row, outline, and (multi-pane) focus ring, painted after the
/// terminal rows. The 2-pixel ring is 1 pixel on the slot edge and 1 in the
/// gap outside it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_pane_chrome(
    buffer: &mut [u32],
    stride: usize,
    chrome: ChromeGeom,
    tok: &Tokens,
    accent: Rgb,
    slot: Rect,
    surface: Rgb,
    header: &PaneHeader<'_>,
    ring: bool,
    // Light-cycle sweep (issue #111): Some(0..1 progress) traces the ring
    // clockwise from the top-left instead of painting it at once; None (or
    // >= 1.0) is the settled 2 px ring. `cycle_head` draws the 3 px vehicle
    // box at the leading edge, trail-only when false.
    cycle: Option<f32>,
    cycle_head: bool,
) {
    let s = |d: f32| d * chrome.scale_milli as f32 / 1000.0;
    let p = |d: f32| chrome.px(d);
    let r = s(PANE_RADIUS);
    let head_h = p(PANE_HEADER_H).min(slot.h);
    if slot.w < p(40.0) || head_h == 0 {
        return;
    }
    let focus_row = header.focused && ring;
    // Title row ground: the focus tint, or the pane surface.
    let row_fill = if focus_row { tok.title_focus } else { surface };
    // Handle hover fill sits under the dot and name (issue #109).
    if header.handle_hover {
        if let Some(zone) = pane_handle_rect(chrome, slot, header.name, header.status, focus_row) {
            fill_round_rect(
                buffer,
                stride,
                Rect::new(zone.x, slot.y + 2, zone.w, head_h.saturating_sub(4)),
                s(6.0),
                tok.title_hover,
                0xff,
            );
        }
    }
    let head = Rect::new(slot.x, slot.y, slot.w, head_h);
    fill_round_rect(buffer, stride, head, r, row_fill, 0xff);
    let lower = Rect::new(slot.x, slot.y + head_h / 2, slot.w, head_h - head_h / 2);
    for y in lower.y..lower.y + lower.h {
        for x in lower.x..lower.right() {
            set(buffer, stride, x, y, pack_argb(0xff, row_fill));
        }
    }
    let rule = if focus_row {
        tok.title_focus_line
    } else {
        tok.title_line
    };
    for x in slot.x..slot.right() {
        set(
            buffer,
            stride,
            x,
            slot.y + head_h - 1,
            pack_argb(0xff, rule),
        );
    }
    // Dot, name, meta.
    let cy = slot.y as f32 + (head_h - 1) as f32 / 2.0;
    let mut x = slot.x as f32 + s(HEADER_PAD_X);
    paint_header_dot(
        buffer,
        stride,
        chrome,
        x + s(HEADER_DOT) / 2.0,
        cy,
        header.dot,
        tok,
    );
    x += s(HEADER_DOT) + s(INNER_GAP);
    let px = s(HEADER_TEXT);
    let status_w = status_width(chrome, header.status);
    let dock = header.dock.then(|| pane_dock_rect(chrome, slot)).flatten();
    // The Dock button takes the right end; status and name move left of it.
    let dock_reserve = dock.map_or(0, |rect| slot.right() - rect.x + p(INNER_GAP));
    let text_end = slot
        .right()
        .saturating_sub(p(HEADER_PAD_X) + status_w.ceil() as usize + p(INNER_GAP) + dock_reserve);
    let (face, name_ink) = if focus_row {
        (Face::SemiBold, tok.text_strong)
    } else {
        (Face::Regular, tok.text)
    };
    let name = ellipsize(face, px, header.name, (text_end as f32 - x).max(0.0));
    x = draw_text(
        buffer, stride, x, cy, face, px, &name, name_ink, slot.x, text_end,
    );
    if let Some(meta) = header.meta.filter(|m| !m.is_empty()) {
        let start = x + s(INNER_GAP);
        let meta = ellipsize(Face::Regular, px, meta, (text_end as f32 - start).max(0.0));
        let ink = if focus_row {
            tok.muted_focus
        } else {
            tok.muted
        };
        draw_text(
            buffer,
            stride,
            start,
            cy,
            Face::Regular,
            px,
            &meta,
            ink,
            slot.x,
            text_end,
        );
    }
    if let Some(rect) = dock {
        fill_round_rect(buffer, stride, rect, s(6.0), tok.title_hover, 0xff);
        let label_w = text_width(Face::SemiBold, px, DOCK_LABEL);
        draw_text(
            buffer,
            stride,
            rect.x as f32 + (rect.w as f32 - label_w) / 2.0,
            cy,
            Face::SemiBold,
            px,
            DOCK_LABEL,
            tok.text_strong,
            rect.x,
            rect.right(),
        );
    }
    // Status on the right (left of a Dock button).
    let mut sx = slot.right() as f32 - s(HEADER_PAD_X) - status_w - dock_reserve as f32;
    let muted = if focus_row {
        tok.muted_focus
    } else {
        tok.muted
    };
    match header.status {
        PaneStatus::Attention => {
            draw_text(
                buffer,
                stride,
                sx,
                cy,
                Face::SemiBold,
                px,
                "needs you",
                tok.attention,
                slot.x,
                slot.right(),
            );
        }
        PaneStatus::Mail(count) => {
            envelope(buffer, stride, sx, cy, s(14.0), s(1.3), tok.unseen);
            sx += s(14.0) + s(6.0);
            draw_text(
                buffer,
                stride,
                sx,
                cy,
                Face::Regular,
                px,
                &count.to_string(),
                tok.unseen_text,
                slot.x,
                slot.right(),
            );
        }
        PaneStatus::Unseen => {
            draw_text(
                buffer,
                stride,
                sx,
                cy,
                Face::Regular,
                px,
                "new output",
                tok.unseen_text,
                slot.x,
                slot.right(),
            );
        }
        PaneStatus::Running => {
            draw_text(
                buffer,
                stride,
                sx,
                cy,
                Face::Regular,
                px,
                "running",
                muted,
                slot.x,
                slot.right(),
            );
        }
        PaneStatus::Focused => {
            draw_text(
                buffer,
                stride,
                sx,
                cy,
                Face::Regular,
                px,
                "focused",
                muted,
                slot.x,
                slot.right(),
            );
        }
        PaneStatus::Quiet => {}
    }
    // Outline, then the focus ring over it.
    let (x0, y0) = (slot.x as f32, slot.y as f32);
    let (x1, y1) = (slot.right() as f32, (slot.y + slot.h) as f32);
    if ring && header.focused {
        if let Some(progress) = cycle.filter(|p| *p < 1.0) {
            // Mid-sweep the untraced remainder stays a neutral hairline;
            // the accent trail settles into the 2 px ring at completion.
            stroke_round_rect(buffer, stride, x0, y0, x1, y1, r, 1.0, tok.hairline);
            let sweep = RingSweep::for_slot(slot, r);
            let traced = sweep.traced_at(progress, graphite_core::MotionCurve::Linear);
            paint_ring_sweep(
                &sweep,
                buffer,
                stride,
                traced,
                accent,
                tok.cycle_head,
                cycle_head,
            );
        } else {
            stroke_round_rect(
                buffer,
                stride,
                x0 - 1.0,
                y0 - 1.0,
                x1 + 1.0,
                y1 + 1.0,
                r + 1.0,
                2.0,
                accent,
            );
        }
    } else if header.handle_hover {
        stroke_round_rect(buffer, stride, x0, y0, x1, y1, r, 2.0, tok.hover_outline);
    } else {
        stroke_round_rect(buffer, stride, x0, y0, x1, y1, r, 1.0, tok.hairline);
    }
}

/// Header regions that change when a pane starts or stops running.
///
/// Both rects stay inside the title row. They are not chrome boxes: a stable
/// box would be republished on every pulse, and a box that appears only while
/// the pane is running would expand to the whole slot when it disappears.
pub(crate) fn activity_header_rects(chrome: ChromeGeom, slot: Rect) -> Vec<Rect> {
    graphite_core::activity_header_rects(chrome.scale_milli, slot)
}

fn status_width(chrome: ChromeGeom, status: PaneStatus) -> f32 {
    graphite_core::status_width(&ChromeMetrics, chrome.scale_milli, status)
}

fn envelope(buffer: &mut [u32], stride: usize, x: f32, cy: f32, w: f32, width: f32, ink: Rgb) {
    let h = w * 11.0 / 14.0;
    let (x0, y0, x1, y1) = (
        x + width / 2.0,
        cy - h / 2.0 + width / 2.0,
        x + w - width / 2.0,
        cy + h / 2.0 - width / 2.0,
    );
    stroke_line(buffer, stride, x0, y0, x1, y0, width, ink);
    stroke_line(buffer, stride, x1, y0, x1, y1, width, ink);
    stroke_line(buffer, stride, x1, y1, x0, y1, width, ink);
    stroke_line(buffer, stride, x0, y1, x0, y0, width, ink);
    let mid = (x0 + x1) / 2.0;
    stroke_line(buffer, stride, x0, y0, mid, cy + h * 0.1, width, ink);
    stroke_line(buffer, stride, mid, cy + h * 0.1, x1, y0, width, ink);
}

// ---------------------------------------------------------------------------
// Spaces bar (bottom or top)

/// Pixel width of a Graphite left/right column for `space_rail_width_cols`.
pub(crate) fn side_rail_px(chrome: ChromeGeom, cols: usize) -> usize {
    graphite_core::side_rail_px(chrome.scale_milli, cols)
}

pub(crate) fn side_header_px(chrome: ChromeGeom) -> usize {
    graphite_core::side_header_px(chrome.scale_milli)
}

pub(crate) fn side_footer_px(chrome: ChromeGeom) -> usize {
    graphite_core::side_footer_px(chrome.scale_milli)
}

pub(crate) fn side_chip_px(chrome: ChromeGeom, pane_names: bool) -> usize {
    graphite_core::side_chip_px(chrome.scale_milli, pane_names)
}

pub(crate) fn side_gap_px(chrome: ChromeGeom) -> usize {
    graphite_core::side_gap_px(chrome.scale_milli)
}

pub(crate) fn side_pad_px(chrome: ChromeGeom) -> usize {
    graphite_core::side_pad_px(chrome.scale_milli)
}

pub(crate) fn side_thumb_px(chrome: ChromeGeom) -> usize {
    graphite_core::side_thumb_px(chrome.scale_milli)
}

pub(crate) fn side_thumb_min_px(chrome: ChromeGeom) -> usize {
    graphite_core::side_thumb_min_px(chrome.scale_milli)
}

/// Columns saved by a drag to `px`, so 220 design px lands on 18 columns.
pub(crate) fn side_cols_for_px(px: f64, scale_milli: u32, max_cols: usize) -> usize {
    graphite_core::side_cols_for_px(px, scale_milli, max_cols)
}

/// Chip width for a Space name. The right close target is drawn only on hover.
pub(crate) fn rail_chip_width(chrome: ChromeGeom, label: &str, current: bool) -> usize {
    graphite_core::rail_chip_width(&ChromeMetrics, chrome.scale_milli, label, current)
}

pub(crate) fn rail_close_width(chrome: ChromeGeom) -> usize {
    graphite_core::rail_close_width(chrome.scale_milli)
}

pub(crate) fn rail_plus_width(chrome: ChromeGeom) -> usize {
    graphite_core::rail_plus_width(&ChromeMetrics, chrome.scale_milli)
}

/// One chip on the spaces bar.
pub(crate) struct RailChip<'a> {
    /// The rail's full-height slot for this chip.
    pub slot: Rect,
    pub label: &'a str,
    pub current: bool,
    /// Keyboard focus (`space_rail_focus`).
    pub focused: bool,
    pub editing: bool,
    pub hovered: bool,
    pub close_hovered: bool,
}

fn rail_chip_rect(chrome: ChromeGeom, slot: Rect) -> Rect {
    let h = chrome.px(RAIL_CHIP_H).min(slot.h);
    Rect::new(slot.x, slot.y + (slot.h - h) / 2, slot.w, h)
}

/// Bar ground with its hairline on the pane side.
pub(crate) fn paint_rail_bar(
    buffer: &mut [u32],
    stride: usize,
    tok: &Tokens,
    bar: Rect,
    line_on_top: bool,
    alpha: u8,
) {
    let ground = pack_argb(alpha, tok.status_bar);
    for y in bar.y..bar.y + bar.h {
        for x in bar.x..bar.right() {
            set(buffer, stride, x, y, ground);
        }
    }
    let line_y = if line_on_top {
        bar.y
    } else {
        (bar.y + bar.h).saturating_sub(1)
    };
    for x in bar.x..bar.right() {
        set(buffer, stride, x, line_y, pack_argb(0xff, tok.status_line));
    }
}

pub(crate) fn paint_rail_chip(
    buffer: &mut [u32],
    stride: usize,
    chrome: ChromeGeom,
    tok: &Tokens,
    accent: Rgb,
    chip: &RailChip<'_>,
) {
    let s = |d: f32| d * chrome.scale_milli as f32 / 1000.0;
    let rect = rail_chip_rect(chrome, chip.slot);
    if chip.editing || chip.focused {
        let fill = if chip.current {
            tok.chip_active
        } else {
            tok.status_bar
        };
        outlined_round_rect(buffer, stride, rect, s(5.0), accent, fill);
    } else if chip.current {
        match tok.tab_active_line {
            Some(line) => outlined_round_rect(buffer, stride, rect, s(5.0), line, tok.chip_active),
            None => fill_round_rect(buffer, stride, rect, s(5.0), tok.chip_active, 0xff),
        }
    } else if chip.hovered {
        fill_round_rect(buffer, stride, rect, s(5.0), tok.tab_hover, 0xff);
    }
    let cy = rect.center_y();
    let mut x = rect.x as f32 + s(RAIL_CHIP_PAD_X);
    if chip.current {
        fill_circle(
            buffer,
            stride,
            x + s(RAIL_DOT) / 2.0,
            cy,
            s(RAIL_DOT) / 2.0,
            accent,
        );
        x += s(RAIL_DOT) + s(7.0);
    }
    let close_x = rect.right().saturating_sub(chrome.px(RAIL_CLOSE_W));
    let ink = if chip.current || chip.editing {
        tok.text
    } else {
        tok.muted
    };
    let label = ellipsize(
        Face::Regular,
        s(RAIL_TEXT),
        chip.label,
        (close_x as f32 - x).max(0.0),
    );
    draw_text(
        buffer,
        stride,
        x,
        cy,
        Face::Regular,
        s(RAIL_TEXT),
        &label,
        ink,
        rect.x,
        close_x,
    );
    if chip.hovered && !chip.editing {
        let ccx = close_x as f32 + s(RAIL_CLOSE_W) / 2.0 - s(2.0);
        if chip.close_hovered {
            fill_circle(
                buffer,
                stride,
                ccx,
                cy,
                s(7.0),
                mix_rgb(tok.chip_active, tok.text, 40),
            );
        }
        let arm = s(3.0);
        let ink = if chip.close_hovered {
            tok.text_strong
        } else {
            tok.muted
        };
        stroke_line(
            buffer,
            stride,
            ccx - arm,
            cy - arm,
            ccx + arm,
            cy + arm,
            s(1.3),
            ink,
        );
        stroke_line(
            buffer,
            stride,
            ccx + arm,
            cy - arm,
            ccx - arm,
            cy + arm,
            s(1.3),
            ink,
        );
    }
}

/// `+ New space` (or the overflow chip's label).
pub(crate) fn paint_rail_button(
    buffer: &mut [u32],
    stride: usize,
    chrome: ChromeGeom,
    tok: &Tokens,
    slot: Rect,
    label: &str,
    hovered: bool,
) {
    let s = |d: f32| d * chrome.scale_milli as f32 / 1000.0;
    let rect = rail_chip_rect(chrome, slot);
    if hovered {
        fill_round_rect(buffer, stride, rect, s(5.0), tok.tab_hover, 0xff);
    }
    draw_text(
        buffer,
        stride,
        rect.x as f32 + s(RAIL_CHIP_PAD_X),
        rect.center_y(),
        Face::Regular,
        s(RAIL_TEXT),
        label,
        tok.muted,
        rect.x,
        rect.right(),
    );
}

pub(crate) const RAIL_PLUS: &str = RAIL_PLUS_LABEL;

/// Right-aligned status: `N working · N needs you · Hold Ctrl Shift for
/// shortcuts`. Items drop from the left when the chips leave no room.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_rail_status(
    buffer: &mut [u32],
    stride: usize,
    chrome: ChromeGeom,
    tok: &Tokens,
    bar: Rect,
    left_limit: usize,
    working: usize,
    attention: usize,
) {
    let s = |d: f32| d * chrome.scale_milli as f32 / 1000.0;
    let px = s(RAIL_TEXT);
    let mut items: Vec<(Option<Rgb>, String)> = Vec::new();
    if working > 0 {
        items.push((Some(tok.working), format!("{working} working")));
    }
    if attention > 0 {
        items.push((Some(tok.attention), format!("{attention} needs you")));
    }
    items.push((None, "Hold Ctrl Shift for shortcuts".to_string()));
    let dot_w = s(RAIL_DOT) + s(6.0);
    let sep_w = s(18.0);
    let item_w = |item: &(Option<Rgb>, String)| {
        text_width(Face::Regular, px, &item.1) + if item.0.is_some() { dot_w } else { 0.0 }
    };
    let right = bar.right() as f32 - s(10.0);
    let room = right - left_limit as f32 - s(16.0);
    while !items.is_empty() {
        let total: f32 = items.iter().map(item_w).sum::<f32>() + sep_w * (items.len() - 1) as f32;
        if total <= room {
            break;
        }
        items.remove(0);
    }
    let total: f32 =
        items.iter().map(item_w).sum::<f32>() + sep_w * items.len().saturating_sub(1) as f32;
    let cy = bar.center_y();
    let mut x = right - total;
    for (index, (dot, text)) in items.iter().enumerate() {
        if index > 0 {
            fill_circle(buffer, stride, x + sep_w / 2.0, cy, s(1.3), tok.separator);
            x += sep_w;
        }
        if let Some(color) = dot {
            fill_circle(
                buffer,
                stride,
                x + s(RAIL_DOT) / 2.0,
                cy,
                s(RAIL_DOT) / 2.0,
                *color,
            );
            x += dot_w;
        }
        x = draw_text(
            buffer,
            stride,
            x,
            cy,
            Face::Regular,
            px,
            text,
            tok.muted,
            left_limit,
            bar.right(),
        );
    }
}

// ---------------------------------------------------------------------------
// Side column (left or right): fixed header and footer, scrolling list

/// One two-line Space chip in the side column.
pub(crate) struct SideChip<'a> {
    pub slot: Rect,
    pub label: &'a str,
    pub panes: &'a str,
    pub current: bool,
    pub focused: bool,
    pub editing: bool,
    pub hovered: bool,
    pub close_hovered: bool,
}

/// Everything the side column paints. The list viewport is the band between
/// the header and the footer; chips outside it are not passed in.
pub(crate) struct SideRailPaint<'a> {
    pub column: Rect,
    /// Hairline on the edge that faces the panes.
    pub inner_on_right: bool,
    pub header_h: usize,
    pub footer_h: usize,
    pub tok: &'a Tokens,
    pub accent: Rgb,
    pub chrome: ChromeGeom,
    pub alpha: u8,
    pub plus: Option<Rect>,
    pub plus_label: &'a str,
    pub plus_hovered: bool,
    pub chips: &'a [SideChip<'a>],
    pub working: usize,
    pub attention: usize,
    pub thumb: Option<Rect>,
    pub show_pane_names: bool,
}

pub(crate) fn paint_side_rail(buffer: &mut [u32], stride: usize, paint: &SideRailPaint<'_>) {
    let tok = paint.tok;
    let column = paint.column;
    let ground = pack_argb(paint.alpha, tok.status_bar);
    for y in column.y..column.y.saturating_add(column.h) {
        for x in column.x..column.right() {
            set(buffer, stride, x, y, ground);
        }
    }
    let line_x = if paint.inner_on_right {
        column.right().saturating_sub(1)
    } else {
        column.x
    };
    let line = pack_argb(0xff, tok.status_line);
    for y in column.y..column.y.saturating_add(column.h) {
        set(buffer, stride, line_x, y, line);
    }
    let header_bottom = column.y.saturating_add(paint.header_h.min(column.h));
    for x in column.x..column.right() {
        set(buffer, stride, x, header_bottom.saturating_sub(1), line);
    }
    let footer_top = column
        .y
        .saturating_add(column.h)
        .saturating_sub(paint.footer_h.min(column.h));
    if footer_top > column.y {
        for x in column.x..column.right() {
            set(buffer, stride, x, footer_top, line);
        }
    }
    let s = |d: f32| d * paint.chrome.scale_milli as f32 / 1000.0;
    let pad = side_pad_px(paint.chrome);
    let title_right = paint
        .plus
        .map(|plus| plus.x.saturating_sub(pad))
        .unwrap_or(column.right().saturating_sub(pad));
    draw_text(
        buffer,
        stride,
        column.x as f32 + pad as f32,
        column.y as f32 + paint.header_h as f32 / 2.0,
        Face::SemiBold,
        s(TAB_TEXT),
        "Spaces",
        tok.text,
        column.x,
        title_right,
    );
    if let Some(slot) = paint.plus {
        paint_rail_button(
            buffer,
            stride,
            paint.chrome,
            tok,
            slot,
            paint.plus_label,
            paint.plus_hovered,
        );
    }
    for chip in paint.chips {
        paint_side_chip(buffer, stride, paint, chip);
    }
    if let Some(thumb) = paint.thumb {
        fill_round_rect(buffer, stride, thumb, s(3.0), tok.separator, 0xff);
    }
    paint_side_footer(buffer, stride, paint, footer_top);
}

fn paint_side_chip(
    buffer: &mut [u32],
    stride: usize,
    paint: &SideRailPaint<'_>,
    chip: &SideChip<'_>,
) {
    let s = |d: f32| d * paint.chrome.scale_milli as f32 / 1000.0;
    let tok = paint.tok;
    let rect = chip.slot;
    if chip.editing || chip.focused {
        let fill = if chip.current {
            tok.chip_active
        } else {
            tok.status_bar
        };
        outlined_round_rect(buffer, stride, rect, s(6.0), paint.accent, fill);
    } else if chip.current {
        match tok.tab_active_line {
            Some(line) => outlined_round_rect(buffer, stride, rect, s(6.0), line, tok.chip_active),
            None => fill_round_rect(buffer, stride, rect, s(6.0), tok.chip_active, 0xff),
        }
    } else if chip.hovered {
        fill_round_rect(buffer, stride, rect, s(6.0), tok.tab_hover, 0xff);
    }
    let close_x = rect.right().saturating_sub(paint.chrome.px(RAIL_CLOSE_W));
    let name_y = if paint.show_pane_names {
        rect.y as f32 + rect.h as f32 * 0.34
    } else {
        rect.center_y()
    };
    let mut x = rect.x as f32 + s(RAIL_CHIP_PAD_X);
    if chip.current {
        fill_circle(
            buffer,
            stride,
            x + s(RAIL_DOT) / 2.0,
            name_y,
            s(RAIL_DOT) / 2.0,
            paint.accent,
        );
        x += s(RAIL_DOT) + s(7.0);
    }
    let ink = if chip.current || chip.editing {
        tok.text
    } else {
        tok.muted
    };
    let label = ellipsize(
        Face::Regular,
        s(RAIL_TEXT),
        chip.label,
        (close_x as f32 - x).max(0.0),
    );
    draw_text(
        buffer,
        stride,
        x,
        name_y,
        Face::Regular,
        s(RAIL_TEXT),
        &label,
        ink,
        rect.x,
        close_x,
    );
    if paint.show_pane_names && !chip.panes.is_empty() && !chip.editing {
        let panes = ellipsize(
            Face::Regular,
            s(11.0),
            chip.panes,
            (close_x as f32 - rect.x as f32 - s(RAIL_CHIP_PAD_X)).max(0.0),
        );
        draw_text(
            buffer,
            stride,
            rect.x as f32 + s(RAIL_CHIP_PAD_X),
            rect.y as f32 + rect.h as f32 * 0.72,
            Face::Regular,
            s(11.0),
            &panes,
            tok.muted,
            rect.x,
            close_x,
        );
    }
    if chip.hovered && !chip.editing {
        let cy = name_y;
        let ccx = close_x as f32 + s(RAIL_CLOSE_W) / 2.0 - s(2.0);
        if chip.close_hovered {
            fill_circle(
                buffer,
                stride,
                ccx,
                cy,
                s(7.0),
                mix_rgb(tok.chip_active, tok.text, 40),
            );
        }
        let arm = s(3.0);
        let ink = if chip.close_hovered {
            tok.text_strong
        } else {
            tok.muted
        };
        stroke_line(
            buffer,
            stride,
            ccx - arm,
            cy - arm,
            ccx + arm,
            cy + arm,
            s(1.3),
            ink,
        );
        stroke_line(
            buffer,
            stride,
            ccx + arm,
            cy - arm,
            ccx - arm,
            cy + arm,
            s(1.3),
            ink,
        );
    }
}

fn paint_side_footer(
    buffer: &mut [u32],
    stride: usize,
    paint: &SideRailPaint<'_>,
    footer_top: usize,
) {
    let s = |d: f32| d * paint.chrome.scale_milli as f32 / 1000.0;
    let tok = paint.tok;
    let px = s(RAIL_TEXT);
    let pad = side_pad_px(paint.chrome) as f32;
    let left = paint.column.x as f32 + pad;
    let right = paint
        .column
        .right()
        .saturating_sub(side_pad_px(paint.chrome));
    let footer_h = paint.column.y + paint.column.h - footer_top;
    let mut rows: Vec<(Option<Rgb>, String)> = Vec::new();
    if paint.working > 0 {
        rows.push((Some(tok.working), format!("{} working", paint.working)));
    }
    if paint.attention > 0 {
        rows.push((
            Some(tok.attention),
            format!("{} needs you", paint.attention),
        ));
    }
    rows.push((None, "Hold Ctrl Shift for shortcuts".to_string()));
    let row_h = if rows.len() <= 1 {
        footer_h as f32
    } else {
        footer_h as f32 / rows.len() as f32
    };
    for (index, (dot, text)) in rows.iter().enumerate() {
        let cy = footer_top as f32 + row_h * (index as f32 + 0.5);
        let mut x = left;
        if let Some(color) = dot {
            fill_circle(
                buffer,
                stride,
                x + s(RAIL_DOT) / 2.0,
                cy,
                s(RAIL_DOT) / 2.0,
                *color,
            );
            x += s(RAIL_DOT) + s(6.0);
        }
        let label = ellipsize(Face::Regular, px, text, (right as f32 - x).max(0.0));
        draw_text(
            buffer,
            stride,
            x,
            cy,
            Face::Regular,
            px,
            &label,
            tok.muted,
            paint.column.x,
            right,
        );
    }
}

// ---------------------------------------------------------------------------
// Combined sidebar (issue #113, issue #174).
//
// `layout = "sidebar"` swaps the tabs bar and the spaces bar for one tree
// column (Spaces → tabs → panes) plus a 44 px header over the panes with
// the breadcrumb and the arrangement buttons. Graphite and classic both
// paint it. The column width is the user's, and a collapse draws the icon
// strip instead of the tree.

/// Tree and footer text size.
const SIDEBAR_TEXT: f32 = 12.0;
/// Indent per tree depth.
const SIDEBAR_INDENT: f32 = 14.0;
/// Status dot diameter.
const SIDEBAR_DOT: f32 = 6.0;
const SIDEBAR_ROW_ICON: f32 = 14.0;
/// Icon box inside a segment, and its interior tint.
const ARRANGE_ICON_W: f32 = 16.0;
const ARRANGE_ICON_H: f32 = 12.0;
const ARRANGE_TINT: f32 = 0.3;
/// Tooltip chip under a hovered arrangement button.
const TOOLTIP_H: f32 = 22.0;
const TOOLTIP_PAD_X: f32 = 8.0;
const TOOLTIP_GAP: f32 = 6.0;
pub(crate) type SidebarRow<'a> = graphite_core::SidebarRow<'a>;

pub(crate) type SidebarLayout = graphite_core::SidebarLayout;
pub(crate) fn sidebar_layout(
    chrome: ChromeGeom,
    column: Rect,
    row_count: usize,
    scroll: usize,
) -> SidebarLayout {
    graphite_core::sidebar_layout(chrome.scale_milli, column, row_count, scroll)
}

/// Pair each painted sidebar slot with the corresponding absolute row index.
/// `sidebar_layout` starts its slots at `first_row` when the list is scrolled.
pub(crate) fn sidebar_rows_in_view<'a, T>(
    rows: &'a [T],
    layout: &SidebarLayout,
) -> Vec<(usize, &'a T, Rect)> {
    graphite_core::sidebar_rows_in_view(rows, layout)
}

pub(crate) type SidebarHeaderLayout = graphite_core::SidebarHeaderLayout;

pub(crate) fn sidebar_header_layout(chrome: ChromeGeom, span: Rect) -> SidebarHeaderLayout {
    graphite_core::sidebar_header_layout(chrome.scale_milli, span)
}

/// The tree column: title band, rows, footer actions, scrollbar thumb.
pub(crate) struct SidebarPaint<'a> {
    pub chrome: ChromeGeom,
    pub tok: &'a Tokens,
    pub accent: Rgb,
    pub layout: &'a SidebarLayout,
    pub title: &'a str,
    pub rows: &'a [SidebarRow<'a>],
    pub actions: [&'a str; 3],
    /// Chord hint after Commands (`Ctrl Shift P`); empty hides it.
    pub commands_hint: &'a str,
    pub action_hovered: Option<usize>,
    pub alpha: u8,
    /// Grip along the inner edge, drawn in the accent while hot.
    pub grip_hot: bool,
    /// Sidebar docked on the right: the grip is the column's left edge.
    pub dock_right: bool,
    /// Header control that collapses or expands the column.
    pub toggle: Rect,
    pub toggle_hovered: bool,
    /// Expand-all / collapse-all for Space groups; empty when unused.
    pub tree_fold: Rect,
    pub tree_fold_hovered: bool,
    /// Next click expands every Space when true; otherwise collapses them.
    pub tree_fold_expand: bool,
    /// Per-row sidebar glyphs; empty skips icons in the expanded tree.
    pub row_seats: &'a [crate::sidebar_width::Seat],
}

pub(crate) fn paint_sidebar(buffer: &mut [u32], stride: usize, paint: &SidebarPaint<'_>) {
    let tok = paint.tok;
    let column = paint.layout.column;
    let ground = pack_argb(paint.alpha, tok.status_bar);
    for y in column.y..column.y.saturating_add(column.h) {
        for x in column.x..column.right() {
            set(buffer, stride, x, y, ground);
        }
    }
    let line = pack_argb(0xff, tok.status_line);
    let s = |d: f32| d * paint.chrome.scale_milli as f32 / 1000.0;
    let pad = paint.chrome.px(12.0);
    let fold = paint.tree_fold;
    let title_right = if fold.w > 0 {
        if paint.dock_right {
            fold.x.min(column.right())
        } else {
            fold.x.min(paint.toggle.x).min(column.right())
        }
    } else if paint.dock_right {
        column.right()
    } else {
        paint.toggle.x.min(column.right())
    };
    let title_left = if paint.dock_right {
        paint.toggle.right().max(column.x)
    } else {
        column.x
    };
    draw_text(
        buffer,
        stride,
        title_left as f32 + pad as f32,
        paint.layout.head.y as f32 + paint.layout.head.h as f32 / 2.0,
        Face::SemiBold,
        s(TAB_TEXT),
        paint.title,
        tok.text,
        title_left,
        title_right,
    );
    paint_sidebar_tree_fold(
        buffer,
        stride,
        paint.chrome,
        fold,
        paint.tree_fold_expand,
        paint.tree_fold_hovered,
        tok,
    );
    paint_sidebar_toggle(
        buffer,
        stride,
        paint.chrome,
        paint.toggle,
        true,
        paint.dock_right,
        paint.toggle_hovered,
        tok,
    );
    for x in column.x..column.right() {
        set(
            buffer,
            stride,
            x,
            paint
                .layout
                .head
                .y
                .saturating_add(paint.layout.head.h)
                .saturating_sub(1),
            line,
        );
    }
    for (index, row) in paint.rows.iter().enumerate() {
        let seat = paint.row_seats.get(index);
        paint_sidebar_row(buffer, stride, paint, row, seat);
    }
    if let Some(thumb) = paint.layout.thumb {
        fill_round_rect(buffer, stride, thumb, s(3.0), tok.separator, 0xff);
    }
    let foot_top = paint.layout.foot.y;
    for x in column.x..column.right() {
        set(buffer, stride, x, foot_top, line);
    }
    for (index, slot) in paint.layout.actions.iter().enumerate() {
        let hovered = paint.action_hovered == Some(index);
        if hovered {
            fill_round_rect(buffer, stride, *slot, s(5.0), tok.tab_hover, 0xff);
        }
        let end = draw_text(
            buffer,
            stride,
            slot.x as f32 + pad as f32,
            slot.center_y(),
            Face::Regular,
            s(SIDEBAR_TEXT),
            paint.actions[index],
            tok.muted,
            slot.x,
            slot.right(),
        );
        if index == 2 && !paint.commands_hint.is_empty() {
            let hint = ellipsize(
                Face::Regular,
                s(SIDEBAR_TEXT),
                paint.commands_hint,
                (slot.right().saturating_sub(pad) as f32 - end - s(8.0)).max(0.0),
            );
            let hint_w = text_width(Face::Regular, s(SIDEBAR_TEXT), &hint);
            draw_text(
                buffer,
                stride,
                slot.right().saturating_sub(pad) as f32 - hint_w,
                slot.center_y(),
                Face::Regular,
                s(SIDEBAR_TEXT),
                &hint,
                tok.muted,
                slot.x,
                slot.right(),
            );
        }
    }
    // The grip stays on top of rows and the footer rule.
    paint_sidebar_grip(
        buffer,
        stride,
        column,
        paint.chrome,
        paint.dock_right,
        paint.grip_hot,
        paint.accent,
        tok.status_line,
    );
}

fn paint_sidebar_row(
    buffer: &mut [u32],
    stride: usize,
    paint: &SidebarPaint<'_>,
    row: &SidebarRow<'_>,
    seat: Option<&crate::sidebar_width::Seat>,
) {
    let tok = paint.tok;
    let s = |d: f32| d * paint.chrome.scale_milli as f32 / 1000.0;
    let slot = row.slot;
    if row.selected {
        match tok.tab_active_line {
            Some(line) => outlined_round_rect(buffer, stride, slot, s(6.0), line, tok.tab_active),
            None => fill_round_rect(buffer, stride, slot, s(6.0), tok.tab_active, 0xff),
        }
    } else if row.hovered {
        fill_round_rect(buffer, stride, slot, s(6.0), tok.tab_hover, 0xff);
    }
    let cy = slot.center_y();
    let mut x = slot.x as f32 + s(12.0) + row.depth as f32 * s(SIDEBAR_INDENT);
    if let Some(seat) = seat {
        let icon_w = s(SIDEBAR_ROW_ICON);
        let icon_h = s(SIDEBAR_ROW_ICON);
        let icon = Rect::new(
            x as usize,
            (cy - icon_h / 2.0) as usize,
            icon_w as usize,
            icon_h as usize,
        );
        let ink = if row.selected {
            tok.text_strong
        } else if row.depth == 0 {
            tok.text
        } else {
            tok.muted
        };
        seat_mark(buffer, stride, paint.chrome, *seat, icon, ink, tok.muted);
        x += icon_w + s(6.0);
    }
    if let Some(collapsed) = row.chevron {
        if collapsed {
            chevron_right(buffer, stride, x, cy, s(10.0), s(1.5), tok.muted);
        } else {
            chevron_down(buffer, stride, x, cy, s(10.0), s(1.5), tok.muted);
        }
        x += s(10.0) + s(6.0);
    }
    if let Some(dot) = row.dot {
        let dot_r = s(SIDEBAR_DOT) / 2.0;
        match dot {
            Dot::Idle => stroke_circle(
                buffer,
                stride,
                x + dot_r,
                cy,
                dot_r - s(0.75),
                s(1.5),
                tok.idle,
            ),
            Dot::Working => fill_circle(buffer, stride, x + dot_r, cy, dot_r, tok.working),
            Dot::Unseen => fill_circle(buffer, stride, x + dot_r, cy, dot_r, tok.unseen),
            Dot::Attention => fill_circle(buffer, stride, x + dot_r, cy, dot_r, tok.attention),
        }
        x += s(SIDEBAR_DOT) + s(7.0);
    }
    let mut right = slot.right().saturating_sub(paint.chrome.px(12.0)) as f32;
    if row.mail > 0 {
        let count = row.mail.to_string();
        let badge_w = s(14.0) + s(6.0) + text_width(Face::Regular, s(SIDEBAR_TEXT), &count);
        envelope(
            buffer,
            stride,
            right - badge_w,
            cy,
            s(14.0),
            s(1.3),
            tok.unseen,
        );
        draw_text(
            buffer,
            stride,
            right - badge_w + s(14.0) + s(6.0),
            cy,
            Face::Regular,
            s(SIDEBAR_TEXT),
            &count,
            tok.unseen_text,
            slot.x,
            slot.right(),
        );
        right -= badge_w + s(8.0);
    }
    if let Some(badge) = sidebar_needs_you_label(row.depth, row.needs_you) {
        let badge_w = text_width(Face::SemiBold, s(SIDEBAR_TEXT), &badge);
        draw_text(
            buffer,
            stride,
            right - badge_w,
            cy,
            Face::SemiBold,
            s(SIDEBAR_TEXT),
            &badge,
            tok.attention,
            slot.x,
            slot.right(),
        );
        right -= badge_w + s(8.0);
    }
    let (face, ink) = match row.depth {
        0 => (Face::SemiBold, tok.text),
        1 if row.selected => (Face::Regular, tok.text_strong),
        1 => (Face::Regular, tok.text),
        _ => (Face::Regular, tok.muted),
    };
    let label = ellipsize(face, s(SIDEBAR_TEXT), row.label, (right - x).max(0.0));
    draw_text(
        buffer,
        stride,
        x,
        cy,
        face,
        s(SIDEBAR_TEXT),
        &label,
        ink,
        slot.x,
        slot.right(),
    );
    if row.selected {
        let marker = Rect::new(
            slot.x.saturating_add(paint.chrome.px(2.0)),
            slot.y.saturating_add(paint.chrome.px(4.0)),
            paint.chrome.px(2.0).max(1),
            slot.h.saturating_sub(paint.chrome.px(8.0)),
        );
        fill_round_rect(buffer, stride, marker, s(1.0), paint.accent, 0xff);
    }
}

/// Collapse chevron pointing right (the expanded twin is `chevron_down`).
fn chevron_right(
    buffer: &mut [u32],
    stride: usize,
    x: f32,
    cy: f32,
    size: f32,
    width: f32,
    ink: Rgb,
) {
    let (a, b) = (size * 0.2, size * 0.5);
    let mid = cy - size * 0.1;
    stroke_line(
        buffer,
        stride,
        x + a,
        mid - size * 0.3,
        x + b,
        mid,
        width,
        ink,
    );
    stroke_line(
        buffer,
        stride,
        x + b,
        mid,
        x + a,
        mid + size * 0.3,
        width,
        ink,
    );
}

fn chevron_left(
    buffer: &mut [u32],
    stride: usize,
    x: f32,
    cy: f32,
    size: f32,
    width: f32,
    ink: Rgb,
) {
    let (a, b) = (size * 0.8, size * 0.5);
    let mid = cy - size * 0.1;
    stroke_line(
        buffer,
        stride,
        x + a,
        mid - size * 0.3,
        x + b,
        mid,
        width,
        ink,
    );
    stroke_line(
        buffer,
        stride,
        x + b,
        mid,
        x + a,
        mid + size * 0.3,
        width,
        ink,
    );
}

#[allow(clippy::too_many_arguments)] // buffer, column, dock, and the two colours
fn paint_sidebar_grip(
    buffer: &mut [u32],
    stride: usize,
    column: Rect,
    chrome: ChromeGeom,
    dock_right: bool,
    hot: bool,
    accent: Rgb,
    resting: Rgb,
) {
    let thickness = if hot { chrome.px(3.0).max(2) } else { 1 };
    let x0 = if dock_right {
        column.x
    } else {
        column.right().saturating_sub(thickness)
    };
    let color = pack_argb(0xff, if hot { accent } else { resting });
    for y in column.y..column.y.saturating_add(column.h) {
        for x in x0..x0.saturating_add(thickness).min(column.right()) {
            set(buffer, stride, x, y, color);
        }
    }
}

/// Double-chevron control: collapsed shows right chevrons (the action expands all);
/// expanded shows down chevrons (the action collapses all).
fn paint_sidebar_tree_fold(
    buffer: &mut [u32],
    stride: usize,
    chrome: ChromeGeom,
    slot: Rect,
    expand: bool,
    hovered: bool,
    tok: &Tokens,
) {
    if slot.w == 0 || slot.h == 0 {
        return;
    }
    let s = |d: f32| d * chrome.scale_milli as f32 / 1000.0;
    if hovered {
        fill_round_rect(buffer, stride, slot, s(4.0), tok.tab_hover, 0xff);
    }
    let ink = tok.muted;
    let w = s(1.4);
    let size = s(8.0);
    let cx = slot.x as f32 + slot.w as f32 / 2.0;
    let cy = slot.center_y();
    if expand {
        // Collapsed Spaces: two right-pointing chevrons, the action expands them.
        chevron_right(buffer, stride, slot.x as f32 + s(3.0), cy, size, w, ink);
        chevron_right(buffer, stride, slot.x as f32 + s(7.0), cy, size, w, ink);
    } else {
        // Expanded Spaces: two stacked down-pointing chevrons, the action collapses them.
        chevron_down(buffer, stride, cx, cy - s(3.0), size, w, ink);
        chevron_down(buffer, stride, cx, cy + s(3.0), size, w, ink);
    }
}

#[allow(clippy::too_many_arguments)] // buffer, slot, direction, and hover
fn paint_sidebar_toggle(
    buffer: &mut [u32],
    stride: usize,
    chrome: ChromeGeom,
    slot: Rect,
    expanded: bool,
    dock_right: bool,
    hovered: bool,
    tok: &Tokens,
) {
    if slot.w == 0 || slot.h == 0 {
        return;
    }
    let s = |d: f32| d * chrome.scale_milli as f32 / 1000.0;
    if hovered {
        fill_round_rect(buffer, stride, slot, s(4.0), tok.tab_hover, 0xff);
    }
    let point_left = expanded ^ dock_right;
    let ink = tok.text;
    if point_left {
        chevron_left(
            buffer,
            stride,
            slot.x as f32 + s(4.0),
            slot.center_y(),
            s(10.0),
            s(1.5),
            ink,
        );
    } else {
        chevron_right(
            buffer,
            stride,
            slot.x as f32 + s(4.0),
            slot.center_y(),
            s(10.0),
            s(1.5),
            ink,
        );
    }
}

/// One collapsed-strip icon. The label is the tooltip, not a letter.
pub(crate) struct IconMark {
    pub slot: Rect,
    pub seat: crate::sidebar_width::Seat,
    pub dot: Option<Dot>,
    pub selected: bool,
    pub hovered: bool,
}

pub(crate) struct IconStripPaint<'a> {
    pub chrome: ChromeGeom,
    pub tok: &'a Tokens,
    pub accent: Rgb,
    pub column: Rect,
    pub toggle: Rect,
    pub icons: &'a [IconMark],
    pub actions: &'a [Rect; 3],
    pub action_hovered: Option<usize>,
    pub toggle_hovered: bool,
    pub grip_hot: bool,
    pub dock_right: bool,
    pub alpha: u8,
}

pub(crate) fn paint_icon_strip(buffer: &mut [u32], stride: usize, paint: &IconStripPaint<'_>) {
    let tok = paint.tok;
    let column = paint.column;
    let ground = pack_argb(paint.alpha, tok.status_bar);
    for y in column.y..column.y.saturating_add(column.h) {
        for x in column.x..column.right() {
            set(buffer, stride, x, y, ground);
        }
    }
    paint_sidebar_toggle(
        buffer,
        stride,
        paint.chrome,
        paint.toggle,
        false,
        paint.dock_right,
        paint.toggle_hovered,
        tok,
    );
    for icon in paint.icons {
        paint_seat_icon(buffer, stride, paint, icon);
    }
    for (index, slot) in paint.actions.iter().enumerate() {
        if paint.action_hovered == Some(index) {
            let s = |d: f32| d * paint.chrome.scale_milli as f32 / 1000.0;
            fill_round_rect(buffer, stride, *slot, s(5.0), tok.tab_hover, 0xff);
        }
        paint_action_icon(buffer, stride, paint.chrome, index, *slot, tok.text);
    }
    paint_sidebar_grip(
        buffer,
        stride,
        column,
        paint.chrome,
        paint.dock_right,
        paint.grip_hot,
        paint.accent,
        tok.status_line,
    );
}

fn paint_seat_icon(buffer: &mut [u32], stride: usize, paint: &IconStripPaint<'_>, icon: &IconMark) {
    let tok = paint.tok;
    let slot = icon.slot;
    let s = |d: f32| d * paint.chrome.scale_milli as f32 / 1000.0;
    if icon.selected {
        fill_round_rect(buffer, stride, slot, s(6.0), tok.tab_active, 0xff);
        stroke_round_rect(
            buffer,
            stride,
            slot.x as f32,
            slot.y as f32,
            slot.right() as f32,
            (slot.y + slot.h) as f32,
            s(6.0),
            s(1.5),
            paint.accent,
        );
    } else if icon.hovered {
        fill_round_rect(buffer, stride, slot, s(6.0), tok.tab_hover, 0xff);
    }
    let ink = if icon.selected {
        tok.text_strong
    } else {
        tok.text
    };
    seat_mark(
        buffer,
        stride,
        paint.chrome,
        icon.seat,
        slot,
        ink,
        tok.muted,
    );
    if let Some(dot) = icon.dot {
        let r = s(3.0).max(2.0);
        let (cx, cy) = (
            slot.right() as f32 - r - s(1.0),
            (slot.y + slot.h) as f32 - r - s(1.0),
        );
        let color = match dot {
            Dot::Idle => tok.idle,
            Dot::Working => tok.working,
            Dot::Unseen => tok.unseen,
            Dot::Attention => tok.attention,
        };
        fill_circle(buffer, stride, cx, cy, r, color);
    }
}

fn seat_mark(
    buffer: &mut [u32],
    stride: usize,
    chrome: ChromeGeom,
    seat: crate::sidebar_width::Seat,
    slot: Rect,
    ink: Rgb,
    muted: Rgb,
) {
    use crate::sidebar_width::Seat;
    let s = |d: f32| d * chrome.scale_milli as f32 / 1000.0;
    let cx = slot.x as f32 + slot.w as f32 / 2.0;
    let cy = slot.y as f32 + slot.h as f32 / 2.0;
    let w = s(1.5).max(1.0);
    match seat {
        Seat::Space => {
            let back = Rect::new(
                (cx - s(7.0)) as usize,
                (cy - s(8.0)) as usize,
                s(12.0) as usize,
                s(10.0) as usize,
            );
            let front = Rect::new(
                (cx - s(4.0)) as usize,
                (cy - s(4.0)) as usize,
                s(12.0) as usize,
                s(10.0) as usize,
            );
            fill_round_rect(buffer, stride, back, s(2.0), muted, 0xff);
            outlined_round_rect(buffer, stride, front, s(2.0), ink, muted);
        }
        Seat::Tab => {
            let tab = Rect::new(
                (cx - s(6.0)) as usize,
                (cy - s(5.0)) as usize,
                s(11.0) as usize,
                s(9.0) as usize,
            );
            outlined_round_rect(buffer, stride, tab, s(2.0), ink, muted);
            stroke_line(
                buffer,
                stride,
                cx - s(6.0),
                cy + s(4.0),
                cx + s(5.0),
                cy + s(4.0),
                w,
                ink,
            );
        }
        Seat::Pane => {
            stroke_round_rect(
                buffer,
                stride,
                cx - s(5.0),
                cy - s(6.0),
                cx + s(5.0),
                cy + s(6.0),
                s(2.0),
                w,
                ink,
            );
            stroke_line(
                buffer,
                stride,
                cx - s(2.0),
                cy - s(1.0),
                cx + s(2.0),
                cy - s(1.0),
                w,
                muted,
            );
        }
        Seat::Kiro => {
            stroke_line(
                buffer,
                stride,
                cx - s(6.0),
                cy - s(2.0),
                cx,
                cy + s(5.0),
                w,
                ink,
            );
            stroke_line(
                buffer,
                stride,
                cx,
                cy + s(5.0),
                cx + s(6.0),
                cy - s(2.0),
                w,
                ink,
            );
            stroke_line(buffer, stride, cx - s(3.0), cy, cx + s(3.0), cy, w, muted);
        }
        Seat::Claude => {
            for index in 0..4 {
                let angle = index as f32 * std::f32::consts::FRAC_PI_4;
                let (dx, dy) = (angle.cos() * s(6.0), angle.sin() * s(6.0));
                stroke_line(buffer, stride, cx - dx, cy - dy, cx + dx, cy + dy, w, ink);
            }
        }
        Seat::Codex => {
            let outer = Rect::new(
                (cx - s(6.0)) as usize,
                (cy - s(6.0)) as usize,
                s(12.0) as usize,
                s(12.0) as usize,
            );
            let inner = Rect::new(
                (cx - s(2.5)) as usize,
                (cy - s(2.5)) as usize,
                s(5.0) as usize,
                s(5.0) as usize,
            );
            outlined_round_rect(buffer, stride, outer, s(2.0), ink, muted);
            fill_round_rect(buffer, stride, inner, s(1.0), ink, 0xff);
        }
        Seat::Grok => {
            stroke_circle(buffer, stride, cx, cy, s(6.0), w, ink);
            fill_circle(buffer, stride, cx + s(2.0), cy - s(2.0), s(2.2), ink);
        }
        Seat::Muse => {
            fill_circle(buffer, stride, cx, cy, s(3.0), ink);
            for index in 0..6 {
                let angle = index as f32 * std::f32::consts::FRAC_PI_3;
                stroke_line(
                    buffer,
                    stride,
                    cx + angle.cos() * s(4.5),
                    cy + angle.sin() * s(4.5),
                    cx + angle.cos() * s(7.0),
                    cy + angle.sin() * s(7.0),
                    w,
                    ink,
                );
            }
        }
        Seat::Composer => {
            for row in 0..3 {
                let y = cy - s(4.0) + row as f32 * s(4.0);
                stroke_line(buffer, stride, cx - s(6.0), y, cx + s(4.0), y, w, ink);
            }
            stroke_line(
                buffer,
                stride,
                cx + s(2.0),
                cy - s(7.0),
                cx + s(7.0),
                cy + s(6.0),
                w,
                ink,
            );
        }
    }
}

fn paint_action_icon(
    buffer: &mut [u32],
    stride: usize,
    chrome: ChromeGeom,
    kind: usize,
    slot: Rect,
    ink: Rgb,
) {
    let s = |d: f32| d * chrome.scale_milli as f32 / 1000.0;
    let cx = slot.x as f32 + slot.w as f32 / 2.0;
    let cy = slot.center_y();
    let w = s(1.5).max(1.0);
    match kind {
        0 => {
            stroke_line(buffer, stride, cx - s(5.0), cy, cx + s(5.0), cy, w, ink);
            stroke_line(buffer, stride, cx, cy - s(5.0), cx, cy + s(5.0), w, ink);
        }
        1 => {
            stroke_round_rect(
                buffer,
                stride,
                cx - s(6.0),
                cy - s(6.0),
                cx + s(6.0),
                cy + s(6.0),
                s(2.0),
                w,
                ink,
            );
            stroke_line(buffer, stride, cx - s(3.0), cy, cx + s(3.0), cy, w, ink);
            stroke_line(buffer, stride, cx, cy - s(3.0), cx, cy + s(3.0), w, ink);
        }
        _ => {
            for row in 0..3 {
                let y = cy - s(4.0) + row as f32 * s(4.0);
                fill_circle(buffer, stride, cx, y, s(1.3), ink);
            }
        }
    }
}

/// What the pointer hits in the sidebar: a tree row, a footer action, an
/// arrangement button, the collapse toggle, or the list thumb.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SidebarHit {
    Row(usize),
    /// The trailing "needs you" badge on a tree row (issue #184).
    NeedsYou(usize),
    Action(usize),
    Arrange(usize),
    Toggle,
    /// Expand or collapse every Space group in the tree header.
    TreeFold,
    Thumb,
}

/// Collapse control in the sidebar head, inset from the grip.
pub(crate) fn sidebar_toggle_rect(
    chrome: ChromeGeom,
    column: Rect,
    head: Rect,
    dock_right: bool,
) -> Rect {
    graphite_core::sidebar_toggle_rect(chrome.scale_milli, column, head, dock_right)
}

/// Expand-all / collapse-all control beside the sidebar title.
pub(crate) fn sidebar_tree_fold_rect(
    chrome: ChromeGeom,
    column: Rect,
    toggle: Rect,
    dock_right: bool,
    title: &str,
) -> Rect {
    if toggle.w == 0 || toggle.h == 0 || column.w == 0 {
        return Rect::new(0, 0, 0, 0);
    }
    let gap = chrome.px(4.0);
    let pad = chrome.px(12.0);
    let size = toggle.w.min(toggle.h).min(column.w);
    let y = toggle.y;
    let title_left = if dock_right {
        toggle.right().max(column.x)
    } else {
        column.x
    };
    let title_x = title_left.saturating_add(pad);
    let title_width = text_width(
        Face::SemiBold,
        TAB_TEXT * chrome.scale_milli as f32 / 1000.0,
        title,
    )
    .ceil() as usize;
    let x = title_x.saturating_add(title_width).saturating_add(gap);
    let right = x.saturating_add(size);
    if x < column.x
        || right > column.right()
        || (!dock_right && right.saturating_add(gap) > toggle.x)
    {
        return Rect::new(0, 0, 0, 0);
    }
    Rect::new(x, y, size, size.min(toggle.h))
}

/// Hit-test the painted sidebar: thumb first (it overlaps the list edge),
/// then rows, footer actions, and header buttons.
pub(crate) fn sidebar_needs_you_label(depth: usize, count: usize) -> Option<String> {
    if count == 0 {
        None
    } else if depth == 0 && count > 1 {
        Some(format!("{count} needs you"))
    } else {
        Some("needs you".into())
    }
}

/// Hit box of the trailing needs-you badge, when one is painted.
pub(crate) fn sidebar_needs_you_hit_rect(chrome: ChromeGeom, row: &SidebarRow<'_>) -> Option<Rect> {
    let label = sidebar_needs_you_label(row.depth, row.needs_you)?;
    let s = |d: f32| d * chrome.scale_milli as f32 / 1000.0;
    let slot = row.slot;
    let mut right = slot.right().saturating_sub(chrome.px(12.0)) as f32;
    if row.mail > 0 {
        let count = row.mail.to_string();
        let badge_w = s(14.0) + s(6.0) + text_width(Face::Regular, s(SIDEBAR_TEXT), &count);
        right -= badge_w + s(8.0);
    }
    let badge_w = text_width(Face::SemiBold, s(SIDEBAR_TEXT), &label);
    let left = (right - badge_w).max(slot.x as f32) as usize;
    let width = badge_w.ceil() as usize;
    Some(Rect::new(left, slot.y, width.min(slot.w), slot.h))
}

/// Hit-test inputs for [`sidebar_hit`].
pub(crate) struct SidebarHitTargets<'a> {
    pub rows: &'a [Rect],
    pub needs_you: &'a [(usize, Rect)],
    pub actions: &'a [Rect; 3],
    pub arrange: &'a [Rect; 3],
    pub thumb: Option<Rect>,
    pub toggle: Rect,
    pub tree_fold: Rect,
}

pub(crate) fn sidebar_hit(
    targets: &SidebarHitTargets<'_>,
    px: usize,
    py: usize,
) -> Option<SidebarHit> {
    let empty_actions = [Rect::new(0, 0, 0, 0); 3];
    let empty_arrange = [Rect::new(0, 0, 0, 0); 3];
    let chrome_hit = graphite_core::sidebar_hit(
        &[],
        &empty_actions,
        &empty_arrange,
        targets.thumb,
        targets.toggle,
        px,
        py,
    );
    if let Some(hit) = chrome_hit {
        return Some(match hit {
            graphite_core::SidebarHit::Toggle => SidebarHit::Toggle,
            graphite_core::SidebarHit::Thumb => SidebarHit::Thumb,
            _ => unreachable!(),
        });
    }
    if targets.tree_fold.w > 0 && targets.tree_fold.contains(px, py) {
        return Some(SidebarHit::TreeFold);
    }
    if let Some((row, _)) = targets
        .needs_you
        .iter()
        .find(|(_, rect)| rect.contains(px, py))
    {
        return Some(SidebarHit::NeedsYou(*row));
    }
    if let Some(graphite_core::SidebarHit::Row(row)) = graphite_core::sidebar_hit(
        targets.rows,
        &empty_actions,
        &empty_arrange,
        None,
        Rect::new(0, 0, 0, 0),
        px,
        py,
    ) {
        return Some(SidebarHit::Row(row));
    }
    graphite_core::sidebar_hit(
        &[],
        targets.actions,
        targets.arrange,
        None,
        Rect::new(0, 0, 0, 0),
        px,
        py,
    )
    .map(|hit| match hit {
        graphite_core::SidebarHit::Action(action) => SidebarHit::Action(action),
        graphite_core::SidebarHit::Arrange(button) => SidebarHit::Arrange(button),
        _ => unreachable!(),
    })
}

/// Largest first-row offset for `row_count` rows in a column `column_h`
/// tall: the clamped offset a huge scroll settles on.
pub(crate) fn sidebar_max_scroll(chrome: ChromeGeom, column_h: usize, row_count: usize) -> usize {
    graphite_core::sidebar_max_scroll(chrome.scale_milli, column_h, row_count)
}

/// The 44 px header over the panes: breadcrumb plus arrangement buttons.
pub(crate) struct SidebarHeaderPaint<'a> {
    pub chrome: ChromeGeom,
    pub tok: &'a Tokens,
    pub layout: &'a SidebarHeaderLayout,
    pub crumb: &'a str,
    /// Outline of the selected arrangement segment.
    pub accent: Rgb,
    /// Button for the active tab's current arrangement; `None` when the
    /// panes match none of the three.
    pub arrange_selected: Option<usize>,
    pub arrange_hovered: Option<usize>,
    pub alpha: u8,
}

pub(crate) fn paint_sidebar_header(
    buffer: &mut [u32],
    stride: usize,
    paint: &SidebarHeaderPaint<'_>,
) {
    let tok = paint.tok;
    let span = paint.layout.span;
    if span.w == 0 || span.h == 0 {
        return;
    }
    let ground = pack_argb(paint.alpha, tok.bar);
    for y in span.y..span.y + span.h.saturating_sub(1) {
        for x in span.x..span.right().min(stride) {
            set(buffer, stride, x, y, ground);
        }
    }
    let line = pack_argb(paint.alpha.max(0xff / 2), tok.bar_line);
    for x in span.x..span.right().min(stride) {
        set(buffer, stride, x, span.y + span.h - 1, line);
    }
    let s = |d: f32| d * paint.chrome.scale_milli as f32 / 1000.0;
    draw_text(
        buffer,
        stride,
        paint.layout.crumb.x as f32,
        span.center_y(),
        Face::SemiBold,
        s(TAB_TEXT),
        &ellipsize(
            Face::SemiBold,
            s(TAB_TEXT),
            paint.crumb,
            paint.layout.crumb.w as f32,
        ),
        tok.text,
        span.x,
        paint.layout.crumb.right(),
    );
    // Opaque track and segments keep the icons readable over translucent
    // chrome.
    outlined_round_rect(
        buffer,
        stride,
        paint.layout.track,
        s(7.0),
        tok.field_line,
        tok.field,
    );
    for (index, slot) in paint.layout.buttons.iter().enumerate() {
        if paint.arrange_selected == Some(index) {
            // A 1 design-px accent ring (2 px on a 2x window) so the
            // selection reads even where the active fill matches the track.
            fill_round_rect(buffer, stride, *slot, s(5.0), tok.tab_active, 0xff);
            stroke_round_rect(
                buffer,
                stride,
                slot.x as f32,
                slot.y as f32,
                slot.right() as f32,
                (slot.y + slot.h) as f32,
                s(5.0),
                paint.chrome.px(1.0).max(1) as f32,
                paint.accent,
            );
        } else if paint.arrange_hovered == Some(index) {
            fill_round_rect(buffer, stride, *slot, s(5.0), tok.tab_hover, 0xff);
        }
        arrange_icon(buffer, stride, paint.chrome, index, *slot, tok.text);
    }
}

/// Arrange icon (#162), centred in `slot`: a rounded outline in `ink` with
/// a light tint inside. Single is the bare box, Split adds a vertical
/// divider, and Grid adds both dividers.
fn arrange_icon(
    buffer: &mut [u32],
    stride: usize,
    chrome: ChromeGeom,
    kind: usize,
    slot: Rect,
    ink: Rgb,
) {
    let line = chrome.px(1.0).max(1);
    // Sizes share the line's parity, so each divider covers whole pixels.
    let fit = |d: f32| {
        let v = chrome.px(d);
        (v + (v + line) % 2) as f32
    };
    let (w, h) = (fit(ARRANGE_ICON_W), fit(ARRANGE_ICON_H));
    let x0 = (slot.x + slot.w / 2) as f32 - (w / 2.0).floor();
    let y0 = (slot.y + slot.h / 2) as f32 - (h / 2.0).floor();
    let (x1, y1) = (x0 + w, y0 + h);
    let line = line as f32;
    let radius = line * 2.0;
    shade(buffer, stride, x0, y0, x1, y1, ink, |x, y| {
        (0.5 - round_rect_sd(x, y, x0, y0, x1, y1, radius)).clamp(0.0, 1.0) * ARRANGE_TINT
    });
    stroke_round_rect(buffer, stride, x0, y0, x1, y1, radius, line, ink);
    let (mid_x, mid_y) = (x0 + w / 2.0, y0 + h / 2.0);
    // Square-ended bars between the outline's inner edges.
    let bar = |buffer: &mut [u32], bx0: f32, by0: f32, bx1: f32, by1: f32| {
        let overlap = |c: f32, lo: f32, hi: f32| ((c + 0.5).min(hi) - (c - 0.5).max(lo)).max(0.0);
        shade(buffer, stride, bx0, by0, bx1, by1, ink, |x, y| {
            overlap(x, bx0, bx1) * overlap(y, by0, by1)
        });
    };
    if kind >= 1 {
        bar(
            buffer,
            mid_x - line / 2.0,
            y0 + line,
            mid_x + line / 2.0,
            y1 - line,
        );
    }
    if kind >= 2 {
        bar(
            buffer,
            x0 + line,
            mid_y - line / 2.0,
            x1 - line,
            mid_y + line / 2.0,
        );
    }
}

/// Tooltip chip with `text`, centred under `anchor` (a gap below its
/// bottom edge) and kept inside the buffer. Returns the painted rect.
pub(crate) fn paint_tooltip(
    buffer: &mut [u32],
    stride: usize,
    chrome: ChromeGeom,
    tok: &Tokens,
    anchor: Rect,
    text: &str,
) -> Rect {
    let s = |d: f32| d * chrome.scale_milli as f32 / 1000.0;
    let height = buffer.len() / stride.max(1);
    let shown = ellipsize(
        Face::Regular,
        s(SIDEBAR_TEXT),
        text,
        (stride as f32 - s(TOOLTIP_PAD_X) * 2.0).max(0.0),
    );
    let text = shown.as_str();
    let w =
        (text_width(Face::Regular, s(SIDEBAR_TEXT), text) + s(TOOLTIP_PAD_X) * 2.0).ceil() as usize;
    let h = chrome.px(TOOLTIP_H);
    let x = (anchor.x + anchor.w / 2)
        .saturating_sub(w / 2)
        .min(stride.saturating_sub(w));
    let y = (anchor.y + anchor.h + chrome.px(TOOLTIP_GAP)).min(height.saturating_sub(h));
    let chip = Rect::new(x, y, w.min(stride), h.min(height));
    if chip.w == 0 || chip.h == 0 {
        return chip;
    }
    crate::modal_scrim::frost_around(
        buffer,
        stride,
        chip.x,
        chip.y,
        chip.w,
        chip.h,
        chrome.px(6.0),
    );
    outlined_round_rect(
        buffer,
        stride,
        chip,
        s(5.0),
        tok.tab_active_line.unwrap_or(tok.field_line),
        tok.tab_active,
    );
    draw_text(
        buffer,
        stride,
        chip.x as f32 + s(TOOLTIP_PAD_X),
        chip.center_y(),
        Face::Regular,
        s(SIDEBAR_TEXT),
        text,
        tok.text_strong,
        chip.x,
        chip.right(),
    );
    chip
}

/// PNG writer for the job-only still tests (`mod tests` and the sidebar
/// stills below share it).
#[cfg(test)]
fn write_still_png(path: &std::path::Path, pixels: &[u32], width: usize, height: usize) {
    let file = std::fs::File::create(path).expect("still file");
    let mut encoder = png::Encoder::new(file, width as u32, height as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().expect("png header");
    let mut rgba = vec![0u8; width * height * 4];
    for (i, px) in pixels.iter().enumerate() {
        rgba[i * 4] = ((px >> 16) & 0xff) as u8;
        rgba[i * 4 + 1] = ((px >> 8) & 0xff) as u8;
        rgba[i * 4 + 2] = (px & 0xff) as u8;
        rgba[i * 4 + 3] = ((px >> 24) & 0xff) as u8;
    }
    writer.write_image_data(&rgba).expect("png data");
}

#[cfg(test)]
mod sidebar_render_tests {
    use super::*;

    fn chrome() -> ChromeGeom {
        ChromeGeom {
            graphite: true,
            scale_milli: 1000,
        }
    }

    fn column(height: usize) -> Rect {
        Rect::new(0, 0, SIDEBAR_W.px(chrome()), height)
    }

    #[test]
    fn sidebar_panel_splits_title_list_and_three_actions() {
        let layout = sidebar_layout(chrome(), column(600), 4, 0);
        assert_eq!((layout.column.w, layout.head.h), (256, 44));
        assert_eq!(layout.actions.len(), 3);
        assert_eq!(layout.rows.len(), 4, "short list shows every row");
        assert!(layout.thumb.is_none(), "no overflow, no thumb");
        assert_eq!(layout.first_row, 0);
        // Rows tile the viewport between the title band and the footer.
        assert_eq!(layout.rows[0].y, layout.list.y);
        assert!(layout.rows[3].y + layout.rows[3].h <= layout.foot.y);
        // Footer actions tile the footer top to bottom.
        assert_eq!(layout.actions[0].y, layout.foot.y + chrome().px(8.0));
        for window in layout.actions.windows(2) {
            assert_eq!(window[1].y, window[0].y + window[0].h);
        }
        let last = layout.actions[2];
        assert!(last.y + last.h <= layout.foot.y + layout.foot.h);
    }

    #[test]
    fn sidebar_scroll_clamps_and_thumbs_overflow() {
        let tall = sidebar_layout(chrome(), column(600), 60, 0);
        let thumb = tall.thumb.expect("overflow shows a thumb");
        assert!(thumb.h < tall.list.h);
        assert_eq!(thumb.y, tall.list.y, "top offset parks at the top");
        let scrolled = sidebar_layout(chrome(), column(600), 60, 1000);
        assert!(
            scrolled.first_row > 0,
            "a huge offset clamps to the last page, not past it"
        );
        assert_eq!(
            scrolled.rows.len(),
            tall.rows.len(),
            "last page fills the viewport"
        );
        let thumb = scrolled.thumb.expect("still overflowing");
        assert!(thumb.y > tall.list.y, "thumb follows the offset down");
        assert!(thumb.y + thumb.h <= tall.list.y + tall.list.h);
    }

    #[test]
    fn sidebar_rows_in_view_follow_scrolled_layout_slots() {
        let items: Vec<_> = (0..60).collect();
        let layout = sidebar_layout(chrome(), column(600), items.len(), 1000);
        let rows = sidebar_rows_in_view(&items, &layout);
        assert_eq!(rows.len(), layout.rows.len());
        assert_eq!(
            rows.first().map(|(index, item, _)| (*index, **item)),
            Some((layout.first_row, layout.first_row))
        );
        assert_eq!(
            rows.last().map(|(index, item, _)| (*index, **item)),
            Some((
                layout.first_row + rows.len() - 1,
                layout.first_row + rows.len() - 1
            ))
        );
        assert!(rows
            .iter()
            .zip(layout.rows.iter())
            .all(|((_, _, slot), expected)| slot == expected));
    }

    #[test]
    fn sidebar_header_puts_buttons_right_of_crumb() {
        let span = Rect::new(256, 0, 1024, 44);
        let header = sidebar_header_layout(chrome(), span);
        assert_eq!(header.buttons.len(), 3);
        for (index, button) in header.buttons.iter().enumerate() {
            assert!(button.h > 0 && button.w > 0, "button {index} has size");
            assert!(button.y + button.h <= span.y + span.h);
        }
        for window in header.buttons.windows(2) {
            assert!(window[1].x >= window[0].x + window[0].w);
        }
        let last = header.buttons[2];
        assert!(last.x + last.w <= span.x + span.w);
        assert!(
            header.crumb.x + header.crumb.w <= header.buttons[0].x,
            "crumb never runs under the buttons"
        );
    }

    #[test]
    fn arrange_control_is_a_fixed_track_of_equal_segments() {
        for milli in [1000, 1500, 2000] {
            let chrome = ChromeGeom {
                graphite: true,
                scale_milli: milli,
            };
            let span = Rect::new(256, 0, 1024, chrome.px(44.0));
            let header = sidebar_header_layout(chrome, span);
            let track = header.track;
            assert_eq!(track.w, chrome.px(32.0) * 3 + chrome.px(2.0) * 2);
            assert_eq!(track.h, chrome.px(28.0));
            assert_eq!(track.right(), span.right() - chrome.px(12.0));
            for (index, button) in header.buttons.iter().enumerate() {
                assert_eq!(button.w, chrome.px(32.0), "segment {index} width");
                assert!(track.contains(button.x, button.y));
                assert!(
                    button.right() <= track.right() && button.y + button.h <= track.y + track.h
                );
            }
            for pair in header.buttons.windows(2) {
                assert_eq!(pair[1].x, pair[0].right(), "segments abut, no dead gap");
            }
        }
    }

    fn header_pixels(
        selected: Option<usize>,
        hovered: Option<usize>,
    ) -> (Vec<u32>, usize, SidebarHeaderLayout) {
        let chrome = chrome();
        let (w, h) = (768usize, 44usize);
        let header = sidebar_header_layout(chrome, Rect::new(0, 0, w, h));
        let mut buffer = vec![pack_argb(0xff, DARK.ground); w * h];
        paint_sidebar_header(
            &mut buffer,
            w,
            &SidebarHeaderPaint {
                chrome,
                tok: &DARK,
                layout: &header,
                crumb: "lab / notes",
                accent: rgb(0x5aa2ff),
                arrange_selected: selected,
                arrange_hovered: hovered,
                alpha: 0xff,
            },
        );
        (buffer, w, header)
    }

    #[test]
    fn arrange_icons_draw_in_text_ink_with_dividers() {
        let (buffer, w, header) = header_pixels(None, None);
        let ink = pack_argb(0xff, DARK.text);
        let at = |x: usize, y: usize| buffer[y * w + x];
        for (index, slot) in header.buttons.iter().enumerate() {
            let (cx, cy) = (slot.x + slot.w / 2, slot.y + slot.h / 2);
            let inked = (slot.y..slot.y + slot.h)
                .flat_map(|y| (slot.x..slot.right()).map(move |x| (x, y)))
                .filter(|&(x, y)| at(x, y) == ink)
                .count();
            assert!(
                inked > 20,
                "button {index} draws an outline in the text color"
            );
            // The centre pixel sits on Split's divider and Grid's cross;
            // Single's centre is the tinted interior.
            if index == 0 {
                assert_ne!(at(cx, cy), ink, "Single has no divider");
                assert_ne!(at(cx, cy), pack_argb(0xff, DARK.field), "Single is tinted");
            } else {
                assert_eq!(at(cx, cy), ink, "button {index} divides down the middle");
            }
            if index == 2 {
                assert_eq!(at(cx - 4, cy), ink, "Grid divides across");
            } else {
                assert_ne!(at(cx - 4, cy), ink, "button {index} has no cross bar");
            }
        }
    }

    #[test]
    fn arrange_selected_segment_is_outlined_and_filled() {
        let (plain, w, header) = header_pixels(None, None);
        let (picked, _, _) = header_pixels(Some(1), None);
        let slot = header.buttons[1];
        let accent = pack_argb(0xff, rgb(0x5aa2ff));
        assert_eq!(
            picked[(slot.y + slot.h / 2) * w + slot.x],
            accent,
            "accent outline"
        );
        assert_eq!(
            picked[(slot.y + 2) * w + slot.x + 3],
            pack_argb(0xff, DARK.tab_active),
            "active fill"
        );
        assert_eq!(
            plain[(slot.y + 2) * w + slot.x + 3],
            pack_argb(0xff, DARK.field)
        );
        // Selection never moves the control.
        let (_, _, again) = header_pixels(Some(2), Some(0));
        assert_eq!(again.track, header.track);
        assert_eq!(again.buttons, header.buttons);
        let (hovered, _, _) = header_pixels(None, Some(0));
        let first = header.buttons[0];
        assert_eq!(
            hovered[(first.y + 2) * w + first.x + 3],
            pack_argb(0xff, DARK.tab_hover)
        );
    }

    #[test]
    fn tooltip_names_the_button_under_it_and_stays_on_screen() {
        let chrome = chrome();
        let (w, h) = (400usize, 200usize);
        let mut buffer = vec![pack_argb(0xff, DARK.ground); w * h];
        let anchor = Rect::new(w - 34, 8, 32, 24);
        let chip = paint_tooltip(&mut buffer, w, chrome, &DARK, anchor, "Grid");
        assert!(chip.right() <= w, "clamped to the right edge");
        assert_eq!(chip.y, anchor.y + anchor.h + 6);
        assert!(chip.w as f32 >= text_width(Face::Regular, SIDEBAR_TEXT, "Grid"));
        assert!(
            (chip.y..chip.y + chip.h)
                .flat_map(|y| (chip.x..chip.right()).map(move |x| (x, y)))
                .any(
                    |(x, y)| buffer[y * w + x] != pack_argb(0xff, DARK.tab_active)
                        && buffer[y * w + x] != pack_argb(0xff, DARK.ground)
                ),
            "the name is drawn on the chip"
        );
    }

    fn demo_labels() -> Vec<String> {
        vec![
            "lab".to_string(),
            "notes".to_string(),
            "shell".to_string(),
            "mail".to_string(),
            "inbox".to_string(),
        ]
    }

    fn demo_rows<'a>(slots: &[Rect], labels: &'a [String]) -> Vec<SidebarRow<'a>> {
        let content = [
            (0, Some(false), None, 0, 2, false, false),
            (1, None, Some(Dot::Working), 3, 0, true, false),
            (2, None, None, 0, 0, false, true),
            (0, Some(true), None, 0, 0, false, false),
            (1, None, Some(Dot::Idle), 0, 0, false, false),
        ];
        content
            .iter()
            .zip(slots.iter())
            .zip(labels.iter())
            .map(
                |(((depth, chevron, dot, mail, needs_you, selected, hovered), slot), label)| {
                    SidebarRow {
                        slot: *slot,
                        depth: *depth,
                        chevron: *chevron,
                        dot: *dot,
                        label: label.as_str(),
                        mail: *mail,
                        needs_you: *needs_you,
                        selected: *selected,
                        hovered: *hovered,
                    }
                },
            )
            .collect()
    }

    #[test]
    fn sidebar_needs_you_label_counts_only_space_rows() {
        assert_eq!(
            sidebar_needs_you_label(0, 2).as_deref(),
            Some("2 needs you")
        );
        assert_eq!(sidebar_needs_you_label(1, 1).as_deref(), Some("needs you"));
        assert_eq!(sidebar_needs_you_label(2, 1).as_deref(), Some("needs you"));
        assert!(sidebar_needs_you_label(0, 0).is_none());
    }

    #[test]
    fn sidebar_needs_you_hit_beats_the_row_behind_it() {
        let chrome = chrome();
        let slot = Rect::new(0, 40, 240, 28);
        let row = SidebarRow {
            slot,
            depth: 0,
            chevron: None,
            dot: None,
            label: "lab",
            mail: 0,
            needs_you: 2,
            selected: false,
            hovered: false,
        };
        let badge = sidebar_needs_you_hit_rect(chrome, &row).expect("badge rect");
        let hit = sidebar_hit(
            &SidebarHitTargets {
                rows: &[slot],
                needs_you: &[(0, badge)],
                actions: &[Rect::new(0, 0, 0, 0); 3],
                arrange: &[Rect::new(0, 0, 0, 0); 3],
                thumb: None,
                tree_fold: Rect::new(0, 0, 0, 0),
                toggle: Rect::new(0, 0, 0, 0),
            },
            badge.x + 2,
            badge.y + badge.h / 2,
        );
        assert_eq!(hit, Some(SidebarHit::NeedsYou(0)));
    }

    #[test]
    fn sidebar_hit_prefers_thumb_then_rows_then_buttons() {
        let chrome = chrome();
        let layout = sidebar_layout(chrome, column(600), 60, 0);
        let header = sidebar_header_layout(chrome, Rect::new(256, 0, 768, 44));
        let toggle = sidebar_toggle_rect(chrome, layout.column, layout.head, false);
        let fold = sidebar_tree_fold_rect(chrome, layout.column, toggle, false, "Spaces");
        let label_x = layout.column.x + chrome.px(12.0);
        let label_width = text_width(Face::SemiBold, TAB_TEXT, "Spaces").ceil() as usize;
        assert_eq!(fold.x, label_x + label_width + chrome.px(4.0));
        let right_column = Rect::new(700, 44, 240, 420);
        let right_toggle = sidebar_toggle_rect(chrome, right_column, layout.head, true);
        let right_fold = sidebar_tree_fold_rect(chrome, right_column, right_toggle, true, "Spaces");
        assert_eq!(
            right_fold.x,
            right_toggle.right() + chrome.px(12.0) + label_width + chrome.px(4.0)
        );
        let hit = |x: usize, y: usize| {
            sidebar_hit(
                &SidebarHitTargets {
                    rows: &layout.rows,
                    needs_you: &[],
                    actions: &layout.actions,
                    arrange: &header.buttons,
                    thumb: layout.thumb,
                    tree_fold: fold,
                    toggle,
                },
                x,
                y,
            )
        };
        let thumb = layout.thumb.expect("overflow thumbs for hit priority");
        assert_eq!(hit(thumb.x + 1, thumb.y + 2), Some(SidebarHit::Thumb));
        let row = layout.rows[3];
        // A row away from the thumb edge hits the row, not the thumb.
        assert_eq!(hit(row.x + 4, row.y + row.h / 2), Some(SidebarHit::Row(3)));
        assert_eq!(
            hit(layout.actions[1].x + 4, layout.actions[1].y + 4),
            Some(SidebarHit::Action(1))
        );
        assert_eq!(
            hit(header.buttons[0].x + 4, header.buttons[0].y + 4),
            Some(SidebarHit::Arrange(0))
        );
        assert_eq!(hit(900, 500), None, "pane area is no sidebar hit");
        assert_eq!(hit(layout.column.x, layout.column.y), None);
        assert_eq!(
            hit(toggle.x + 2, toggle.y + toggle.h / 2),
            Some(SidebarHit::Toggle)
        );
        assert!(fold.w > 0, "tree fold sits beside the Spaces title");
        assert_eq!(
            hit(fold.x + 2, fold.y + fold.h / 2),
            Some(SidebarHit::TreeFold)
        );
    }

    #[test]
    fn sidebar_max_scroll_is_the_last_page_offset() {
        let chrome = chrome();
        assert_eq!(sidebar_max_scroll(chrome, 600, 4), 0);
        let max = sidebar_max_scroll(chrome, 600, 60);
        assert!(max > 0);
        assert_eq!(
            sidebar_layout(chrome, column(600), 60, max).first_row,
            max,
            "the max offset shows a full last page"
        );
        assert_eq!(
            sidebar_layout(chrome, column(600), 60, max + 10).first_row,
            max,
            "larger offsets clamp back to it"
        );
    }

    #[test]
    fn sidebar_paint_marks_the_selected_row() {
        let chrome = chrome();
        let layout = sidebar_layout(chrome, column(600), 5, 0);
        let labels = demo_labels();
        let rows = demo_rows(&layout.rows, &labels);
        let accent = rgb(0x5aa2ff);
        let (w, h) = (256usize, 600usize);
        let mut buffer = vec![pack_argb(0xff, DARK.ground); w * h];
        paint_sidebar(
            &mut buffer,
            w,
            &SidebarPaint {
                chrome,
                tok: &DARK,
                accent,
                layout: &layout,
                title: "Spaces",
                rows: &rows,
                actions: ["+ New tab", "+ New space", "Commands"],
                commands_hint: "Ctrl Shift P",
                action_hovered: None,
                alpha: 0xff,
                grip_hot: false,
                dock_right: false,
                toggle: Rect::new(0, 0, 0, 0),
                toggle_hovered: false,
                tree_fold: Rect::new(0, 0, 0, 0),
                tree_fold_hovered: false,
                tree_fold_expand: false,
                row_seats: &[],
            },
        );
        assert!(
            buffer
                .iter()
                .any(|pixel| *pixel != pack_argb(0xff, DARK.ground)),
            "the panel paints over the ground"
        );
        // 2 px accent marker down the selected tab row.
        let marker = layout.rows[1];
        let spot = buffer[(marker.y + marker.h / 2) * w + marker.x + 3];
        assert_eq!(spot, pack_argb(0xff, accent), "selected marker in accent");
    }

    #[test]
    fn right_docked_sidebar_keeps_spaces_title_before_fold_control() {
        let chrome = chrome();
        let (w, h) = (1024usize, 600usize);
        let column = Rect::new(700, 0, 256, h);
        let layout = sidebar_layout(chrome, column, 0, 0);
        let toggle = sidebar_toggle_rect(chrome, column, layout.head, true);
        let fold = sidebar_tree_fold_rect(chrome, column, toggle, true, "Spaces");
        assert!(fold.w > 0);
        let title_start = toggle.right() + chrome.px(12.0);
        assert!(
            title_start < fold.x,
            "title has room before the fold control"
        );

        let ground = pack_argb(0xff, DARK.status_bar);
        let mut buffer = vec![pack_argb(0xff, DARK.ground); w * h];
        paint_sidebar(
            &mut buffer,
            w,
            &SidebarPaint {
                chrome,
                tok: &DARK,
                accent: rgb(0x5aa2ff),
                layout: &layout,
                title: "Spaces",
                rows: &[],
                actions: ["", "", ""],
                commands_hint: "",
                action_hovered: None,
                alpha: 0xff,
                grip_hot: false,
                dock_right: true,
                toggle,
                toggle_hovered: false,
                tree_fold: fold,
                tree_fold_hovered: false,
                tree_fold_expand: false,
                row_seats: &[],
            },
        );

        let title_pixels = (layout.head.y..layout.head.y + layout.head.h)
            .flat_map(|y| (title_start..fold.x).map(move |x| (x, y)))
            .filter(|(x, y)| buffer[y * w + x] != ground)
            .count();
        assert!(
            title_pixels > 0,
            "Spaces title pixels appear before the fold control"
        );
    }

    /// The focused session row carries the same accent marker as its tab.
    /// Set `PRISMATTYC_SIDEBAR_FOCUS_SHOTS` to write the still. A normal
    /// test run only checks pixels.
    #[test]
    fn focused_session_row_shares_the_tab_accent() {
        let chrome = chrome();
        let layout = sidebar_layout(chrome, column(640), 5, 0);
        let labels = [
            "lab".to_string(),
            "prismattyc-3".to_string(),
            "prismattyc-1".to_string(),
            "prismattyc-3".to_string(),
            "composer-2".to_string(),
        ];
        let specs = [
            (0usize, Some(false), false, false),
            (1, None, true, false),
            (2, None, false, false),
            (2, None, true, false),
            (2, None, false, true),
        ];
        let rows: Vec<SidebarRow<'_>> = specs
            .iter()
            .zip(layout.rows.iter())
            .zip(labels.iter())
            .map(
                |((&(depth, chevron, selected, hovered), slot), label)| SidebarRow {
                    slot: *slot,
                    depth,
                    chevron,
                    dot: (depth == 2).then_some(Dot::Idle),
                    label: label.as_str(),
                    mail: 0,
                    needs_you: 0,
                    selected,
                    hovered,
                },
            )
            .collect();
        let accent = rgb(0x5aa2ff);
        let (w, h) = (1024usize, 640usize);
        let mut buffer = vec![pack_argb(0xff, DARK.ground); w * h];
        paint_sidebar(
            &mut buffer,
            w,
            &SidebarPaint {
                chrome,
                tok: &DARK,
                accent,
                layout: &layout,
                title: "Spaces",
                rows: &rows,
                actions: ["+ New tab", "+ New space", "Commands"],
                commands_hint: "Ctrl Shift P",
                action_hovered: None,
                alpha: 0xff,
                grip_hot: false,
                dock_right: false,
                toggle: Rect::new(0, 0, 0, 0),
                toggle_hovered: false,
                tree_fold: Rect::new(0, 0, 0, 0),
                tree_fold_hovered: false,
                tree_fold_expand: false,
                row_seats: &[],
            },
        );
        let focused = layout.rows[3];
        let idle = layout.rows[2];
        let spot = buffer[(focused.y + focused.h / 2) * w + focused.x + 3];
        assert_eq!(spot, pack_argb(0xff, accent), "focused session marker");
        let other = buffer[(idle.y + idle.h / 2) * w + idle.x + 3];
        assert_ne!(other, spot, "an unfocused session has no accent marker");
        if let Some(dir) = std::env::var_os("PRISMATTYC_SIDEBAR_FOCUS_SHOTS") {
            let dir = std::path::PathBuf::from(dir);
            std::fs::create_dir_all(&dir).expect("stills dir");
            write_still_png(&dir.join("focused-session.png"), &buffer, w, h);
        }
    }

    /// Headless presented-frame sequence: hover follows from row A to row B
    /// and clears on leave. Set `PRISMATTYC_DUMP_SIDEBAR_HOVER` to a
    /// directory to write the stills, pixel-diff bounds, and host damage
    /// rects. A plain `cargo test` run still asserts the highlight and
    /// damage without writing files.
    #[test]
    fn sidebar_hover_highlight_follows_and_clears_in_presented_frames() {
        use crate::frame_damage::{
            compose_frame_damage, ChromeSnapshot, FrameDamage, LayoutSnapshot, PixelRect,
        };

        let chrome = chrome();
        let tok = &DARK;
        let accent = rgb(0x5aa2ff);
        let (w, h) = (800usize, 480usize);
        let column_rect = Rect::new(0, 0, SIDEBAR_W.px(chrome), h);
        let layout = sidebar_layout(chrome, column_rect, 4, 0);
        let labels = ["work", "default", "lab", "notes"];
        let row_a = 0usize;
        let row_b = 2usize;
        let selected = 1usize;
        let toggle = sidebar_toggle_rect(chrome, column_rect, layout.head, false);
        let tree_fold = sidebar_tree_fold_rect(chrome, column_rect, toggle, false, "Spaces");

        let paint_rows = |hovered: Option<usize>| -> Vec<SidebarRow<'_>> {
            layout
                .rows
                .iter()
                .enumerate()
                .map(|(index, slot)| SidebarRow {
                    slot: *slot,
                    depth: usize::from(index % 2 == 1),
                    chevron: (index % 2 == 0).then_some(false),
                    dot: (index % 2 == 1).then_some(if index == selected {
                        Dot::Working
                    } else {
                        Dot::Idle
                    }),
                    label: labels[index],
                    mail: 0,
                    needs_you: 0,
                    selected: index == selected,
                    hovered: hovered == Some(index),
                })
                .collect()
        };

        let paint_frame = |hovered: Option<usize>| -> Vec<u32> {
            let mut buffer = vec![pack_argb(0xff, tok.ground); w * h];
            let rows = paint_rows(hovered);
            paint_sidebar(
                &mut buffer,
                w,
                &SidebarPaint {
                    chrome,
                    tok,
                    accent,
                    layout: &layout,
                    title: "Spaces",
                    rows: &rows,
                    actions: ["+ New tab", "+ New space", "Commands"],
                    commands_hint: "",
                    action_hovered: None,
                    alpha: 0xff,
                    grip_hot: false,
                    dock_right: false,
                    toggle,
                    toggle_hovered: false,
                    tree_fold,
                    tree_fold_hovered: false,
                    tree_fold_expand: false,
                    row_seats: &[],
                },
            );
            buffer
        };

        let fill_at = |buffer: &[u32], slot: Rect| {
            buffer[(slot.y + slot.h / 2) * w + slot.x + slot.w.saturating_sub(16)]
        };
        let hover_fill = pack_argb(0xff, tok.tab_hover);
        let ground_fill = pack_argb(0xff, tok.status_bar);
        let selected_fill = pack_argb(0xff, tok.tab_active);

        let idle = paint_frame(None);
        let hover_a = paint_frame(Some(row_a));
        let hover_b = paint_frame(Some(row_b));
        let leave = paint_frame(None);

        assert_eq!(
            fill_at(&hover_a, layout.rows[row_a]),
            hover_fill,
            "row A carries the hover fill"
        );
        assert_ne!(
            fill_at(&hover_a, layout.rows[row_b]),
            hover_fill,
            "row B is not hovered in the first frame"
        );
        assert_eq!(
            fill_at(&hover_b, layout.rows[row_b]),
            hover_fill,
            "row B carries the hover fill after the move"
        );
        assert_ne!(
            fill_at(&hover_b, layout.rows[row_a]),
            hover_fill,
            "row A is no longer hovered after the move"
        );
        assert_eq!(
            fill_at(&leave, layout.rows[row_a]),
            ground_fill,
            "row A is clear after leave"
        );
        assert_eq!(
            fill_at(&leave, layout.rows[row_b]),
            ground_fill,
            "row B is clear after leave"
        );
        assert_eq!(
            fill_at(&hover_a, layout.rows[selected]),
            fill_at(&leave, layout.rows[selected]),
            "the selected row is unchanged by hover"
        );
        assert_eq!(fill_at(&leave, layout.rows[selected]), selected_fill);

        let pixel_bounds =
            |from: &[u32], to: &[u32]| -> Option<(usize, usize, usize, usize, usize)> {
                let mut min_x = w;
                let mut min_y = h;
                let mut max_x = 0usize;
                let mut max_y = 0usize;
                let mut count = 0usize;
                for y in 0..h {
                    for x in 0..w {
                        if from[y * w + x] != to[y * w + x] {
                            count += 1;
                            min_x = min_x.min(x);
                            min_y = min_y.min(y);
                            max_x = max_x.max(x);
                            max_y = max_y.max(y);
                        }
                    }
                }
                (count > 0).then_some((min_x, min_y, max_x, max_y, count))
            };

        let slot_rect = |slot: Rect| PixelRect::new(slot.x, slot.y, slot.w, slot.h);
        let layout_snap = LayoutSnapshot { panes: Vec::new() };
        let chrome_for = |hovered: Option<usize>| ChromeSnapshot {
            hover_boxes: hovered
                .map(|index| vec![slot_rect(layout.rows[index])])
                .unwrap_or_default(),
            ..ChromeSnapshot::default()
        };
        let damage_of = |prior: Option<usize>, current: Option<usize>| {
            compose_frame_damage(
                Some(&layout_snap),
                &layout_snap,
                Some(&chrome_for(prior)),
                &chrome_for(current),
                &[],
                false,
            )
        };
        let move_damage = damage_of(Some(row_a), Some(row_b));
        let leave_damage = damage_of(Some(row_b), None);
        assert!(
            !matches!(move_damage, FrameDamage::Full),
            "a hover move must not force a full-window repaint"
        );
        assert!(
            !matches!(leave_damage, FrameDamage::Full),
            "leaving hover must not force a full-window repaint"
        );
        let move_rects = move_damage.rects_slice();
        let leave_rects = leave_damage.rects_slice();
        assert!(
            !move_rects.is_empty(),
            "move damages the old and new hover boxes"
        );
        assert!(!leave_rects.is_empty(), "leave damages the last hover box");

        let in_row = |bounds: (usize, usize, usize, usize, usize), a: Rect, b: Option<Rect>| {
            let (min_x, min_y, max_x, max_y, _) = bounds;
            let right = |r: Rect| r.x + r.w;
            let bottom = |r: Rect| r.y + r.h;
            let min_slot_x = a.x.min(b.map(|r| r.x).unwrap_or(a.x));
            let min_slot_y = a.y.min(b.map(|r| r.y).unwrap_or(a.y));
            let max_slot_x = right(a).max(b.map(right).unwrap_or(right(a)));
            let max_slot_y = bottom(a).max(b.map(bottom).unwrap_or(bottom(a)));
            min_x >= min_slot_x && min_y >= min_slot_y && max_x < max_slot_x && max_y < max_slot_y
        };
        let enter = pixel_bounds(&idle, &hover_a).expect("entering row A changes pixels");
        let moved = pixel_bounds(&hover_a, &hover_b).expect("moving to row B changes pixels");
        let left = pixel_bounds(&hover_b, &leave).expect("leaving hover changes pixels");
        assert!(
            in_row(enter, layout.rows[row_a], None),
            "enter damage stays inside row A: {enter:?}"
        );
        assert!(
            in_row(moved, layout.rows[row_a], Some(layout.rows[row_b])),
            "move damage stays inside rows A and B: {moved:?}"
        );
        assert!(
            in_row(left, layout.rows[row_b], None),
            "leave damage stays inside row B: {left:?}"
        );

        let Some(dir) = std::env::var_os("PRISMATTYC_DUMP_SIDEBAR_HOVER") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).expect("stills dir");
        write_still_png(&dir.join("01-hover-row-a.png"), &hover_a, w, h);
        write_still_png(&dir.join("02-hover-row-b.png"), &hover_b, w, h);
        write_still_png(&dir.join("03-hover-cleared.png"), &leave, w, h);

        let fmt_bounds = |b: (usize, usize, usize, usize, usize)| {
            format!(
                "x={} y={} w={} h={} changed_pixels={}",
                b.0,
                b.1,
                b.2 - b.0 + 1,
                b.3 - b.1 + 1,
                b.4
            )
        };
        let fmt_rects = |rects: &[PixelRect]| {
            rects
                .iter()
                .map(|r| format!("x={} y={} w={} h={}", r.x, r.y, r.width, r.height))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let slot_line = |name: &str, i: usize| {
            let s = layout.rows[i];
            format!(
                "{name}: label={} x={} y={} w={} h={}",
                labels[i], s.x, s.y, s.w, s.h
            )
        };
        let rev = std::env::var("PRISMATTYC_PROOF_REVISION")
            .ok()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "unknown".to_string());
        let status = format!(
            "headless presented-frame capture (graphite paint_sidebar)\n\
             revision: {rev}\n\
             size: {w}x{h}\n\
             host_status:\n\
               hover_01: Sidebar row A ({a})\n\
               hover_02: Sidebar row B ({b}) after pointer move\n\
               hover_03: none (pointer left the column)\n\
             rows:\n\
               {ra}\n\
               selected: label=default x={sx} y={sy} w={sw} h={sh}\n\
               {rb}\n\
             damage (compose_frame_damage hover_boxes, not Full):\n\
               move A->B: [{move}]\n\
               leave B: [{leave}]\n\
             pixel_diff bounds (presented frames):\n\
               idle->A: {enter}\n\
               A->B: {moved}\n\
               B->cleared: {left}\n",
            rev = rev,
            a = labels[row_a],
            b = labels[row_b],
            ra = slot_line("row_A", row_a),
            rb = slot_line("row_B", row_b),
            sx = layout.rows[selected].x,
            sy = layout.rows[selected].y,
            sw = layout.rows[selected].w,
            sh = layout.rows[selected].h,
            move = fmt_rects(move_rects),
            leave = fmt_rects(leave_rects),
            enter = fmt_bounds(enter),
            moved = fmt_bounds(moved),
            left = fmt_bounds(left),
        );
        std::fs::write(dir.join("status.txt"), status).expect("status");
    }

    /// Job-only stills for design review (issue #113): set
    /// `PRISMATTYC_DUMP_SIDEBAR` to a directory to paint the tree column
    /// and the header over the panes, dark and light, top and scrolled. A
    /// plain `cargo test` run never writes.
    #[test]
    fn dump_sidebar_stills_for_review() {
        let Some(dir) = std::env::var_os("PRISMATTYC_DUMP_SIDEBAR") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).expect("stills dir");
        let chrome = chrome();
        let accent = rgb(0x5aa2ff);
        for (name, tok) in [("dark", &DARK), ("light", &LIGHT)] {
            for (still, scroll) in [("top", 0usize), ("scrolled", 12usize)] {
                let (w, h) = (1024usize, 640usize);
                let mut buffer = vec![pack_argb(0xff, tok.ground); w * h];
                let column_rect = Rect::new(0, 0, SIDEBAR_W.px(chrome), h);
                // Thirty rows overflow the ~20-row viewport, so the
                // scrolled still exercises the thumb.
                let layout = sidebar_layout(chrome, column_rect, 30, scroll);
                let mut owned: Vec<String> = Vec::new();
                for index in 0..30 {
                    owned.push(match index % 7 {
                        0 => "lab".to_string(),
                        1 => "notes".to_string(),
                        2 => "shell".to_string(),
                        3 => "editor".to_string(),
                        4 => "mail".to_string(),
                        5 => "inbox".to_string(),
                        _ => "drafts".to_string(),
                    });
                }
                let paint_rows: Vec<SidebarRow> = layout
                    .rows
                    .iter()
                    .enumerate()
                    .map(|(visible, slot)| {
                        let absolute = layout.first_row + visible;
                        let depth = match absolute % 7 {
                            0 | 4 => 0,
                            1 | 2 | 5 => 1,
                            _ => 2,
                        };
                        SidebarRow {
                            slot: *slot,
                            depth,
                            chevron: if depth == 0 {
                                Some(absolute == 4)
                            } else {
                                None
                            },
                            dot: if depth == 1 {
                                Some(if absolute == 1 {
                                    Dot::Working
                                } else {
                                    Dot::Idle
                                })
                            } else {
                                None
                            },
                            label: owned[absolute].as_str(),
                            mail: if absolute == 1 { 3 } else { 0 },
                            needs_you: if absolute == 0 { 2 } else { 0 },
                            selected: absolute == 1,
                            hovered: absolute == 2,
                        }
                    })
                    .collect();
                let toggle = sidebar_toggle_rect(chrome, column_rect, layout.head, false);
                let tree_fold =
                    sidebar_tree_fold_rect(chrome, column_rect, toggle, false, "Spaces");
                paint_sidebar(
                    &mut buffer,
                    w,
                    &SidebarPaint {
                        chrome,
                        tok,
                        accent,
                        layout: &layout,
                        title: "Spaces",
                        rows: &paint_rows,
                        actions: ["+ New tab", "+ New space", "Commands"],
                        commands_hint: "Ctrl Shift P",
                        action_hovered: None,
                        alpha: 0xff,
                        grip_hot: false,
                        dock_right: false,
                        toggle,
                        toggle_hovered: false,
                        tree_fold,
                        tree_fold_hovered: false,
                        // top still: collapse-all glyph; scrolled: expand-all
                        tree_fold_expand: still == "scrolled",
                        row_seats: &[],
                    },
                );
                let span = Rect::new(column_rect.w, 0, w - column_rect.w, 44);
                let header = sidebar_header_layout(chrome, span);
                paint_sidebar_header(
                    &mut buffer,
                    w,
                    &SidebarHeaderPaint {
                        chrome,
                        tok,
                        layout: &header,
                        crumb: "lab / notes",
                        accent,
                        arrange_selected: Some(1),
                        arrange_hovered: Some(2),
                        alpha: 0xff,
                    },
                );
                paint_tooltip(
                    &mut buffer,
                    w,
                    chrome,
                    tok,
                    Rect::new(header.buttons[2].x, 0, header.buttons[2].w, span.h),
                    graphite_core::SIDEBAR_ARRANGE[2],
                );
                write_still_png(
                    &dir.join(format!("sidebar-{name}-{still}.png")),
                    &buffer,
                    w,
                    h,
                );
            }
        }
    }

    fn pixel(buffer: &[u32], stride: usize, x: usize, y: usize) -> u32 {
        buffer[y * stride + x]
    }

    fn paint_width_frame(
        tok: &Tokens,
        column_w: usize,
        collapsed: bool,
        grip_hot: bool,
        alpha: u8,
    ) -> (Vec<u32>, usize, usize) {
        let chrome = chrome();
        let accent = accent(tok, rgb(0x3d8bfd));
        let margin = 48;
        let (w, h) = (column_w + margin, 420usize);
        let mut buffer = vec![pack_argb(0xff, tok.ground); w * h];
        let column = Rect::new(0, 0, column_w, h);
        if collapsed {
            let head = chrome.px(44.0);
            let row = chrome.px(36.0);
            let action = chrome.px(32.0);
            let strip = crate::sidebar_width::icon_strip(
                0,
                column_w as i32,
                h as i32,
                head as i32,
                row as i32,
                action as i32,
                6,
                0,
            );
            let seats = [
                crate::sidebar_width::Seat::Space,
                crate::sidebar_width::Seat::Tab,
                crate::sidebar_width::Seat::Claude,
                crate::sidebar_width::Seat::Codex,
                crate::sidebar_width::Seat::Grok,
                crate::sidebar_width::Seat::Muse,
            ];
            let icons: Vec<IconMark> = strip
                .icons
                .iter()
                .enumerate()
                .map(|(index, (_, slot))| IconMark {
                    slot: Rect::new(
                        slot.x as usize,
                        slot.y as usize,
                        slot.w as usize,
                        slot.h as usize,
                    ),
                    seat: seats[index],
                    dot: Some(if index == 2 { Dot::Working } else { Dot::Idle }),
                    selected: index == 0 || index == 2,
                    hovered: index == 1,
                })
                .collect();
            let actions = strip.actions.map(|slot| {
                Rect::new(
                    slot.x as usize,
                    slot.y as usize,
                    slot.w as usize,
                    slot.h as usize,
                )
            });
            let toggle = Rect::new(
                strip.toggle.x as usize,
                strip.toggle.y as usize,
                strip.toggle.w as usize,
                strip.toggle.h as usize,
            );
            paint_icon_strip(
                &mut buffer,
                w,
                &IconStripPaint {
                    chrome,
                    tok,
                    accent,
                    column,
                    toggle,
                    icons: &icons,
                    actions: &actions,
                    action_hovered: Some(0),
                    toggle_hovered: false,
                    grip_hot,
                    dock_right: false,
                    alpha,
                },
            );
        } else {
            let layout = sidebar_layout(chrome, column, 4, 0);
            let labels = ["lab", "shell", "claude", "notes"];
            let rows: Vec<SidebarRow> = layout
                .rows
                .iter()
                .enumerate()
                .map(|(index, slot)| SidebarRow {
                    slot: *slot,
                    depth: usize::from(index > 0),
                    chevron: (index == 0).then_some(false),
                    dot: (index == 1).then_some(Dot::Working),
                    label: labels[index],
                    mail: 0,
                    needs_you: 0,
                    selected: index == 1,
                    hovered: false,
                })
                .collect();
            let toggle = sidebar_toggle_rect(chrome, column, layout.head, false);
            paint_sidebar(
                &mut buffer,
                w,
                &SidebarPaint {
                    chrome,
                    tok,
                    accent,
                    layout: &layout,
                    title: "Spaces",
                    rows: &rows,
                    actions: ["+ New tab", "+ New space", "Commands"],
                    commands_hint: "",
                    action_hovered: None,
                    alpha,
                    grip_hot,
                    dock_right: false,
                    toggle,
                    toggle_hovered: false,
                    tree_fold: Rect::new(0, 0, 0, 0),
                    tree_fold_hovered: false,
                    tree_fold_expand: false,
                    row_seats: &[],
                },
            );
        }
        (buffer, w, h)
    }

    #[test]
    fn grip_highlight_follows_the_accent_and_stays_opaque() {
        for tok in [&DARK, &LIGHT] {
            let accent = accent(tok, rgb(0x3d8bfd));
            let (rest, stride, _) = paint_width_frame(tok, 256, false, false, 0xff);
            let (hot, _, _) = paint_width_frame(tok, 256, false, true, 0xff);
            let y = 80;
            let resting = pixel(&rest, stride, 255, y);
            let highlighted = pixel(&hot, stride, 254, y);
            assert_eq!(resting, pack_argb(0xff, tok.status_line));
            assert_ne!(highlighted, resting);
            assert_eq!(highlighted, pack_argb(0xff, accent));
            let other = super::accent(tok, rgb(0xe06c75));
            assert_ne!(accent, other, "two themes of focus colour stay distinct");
        }
        let (frame, stride, _) = paint_width_frame(&DARK, 52, true, true, 140);
        let ground = pixel(&frame, stride, 2, 80);
        assert_eq!(
            (ground >> 24) as u8,
            140,
            "translucent strip ground keeps the bar alpha"
        );
        let grip = pixel(&frame, stride, 50, 80);
        assert_eq!((grip >> 24) as u8, 0xff, "the grip stays opaque");
        let shell = paint_width_frame(&DARK, 52, true, false, 0xff).0;
        let claude = {
            let (frame, _, _) = paint_width_frame(&LIGHT, 52, true, false, 0xff);
            frame
        };
        assert_ne!(
            shell[200 * stride + 26],
            claude[200 * stride + 26],
            "seat marks are shapes, and light chrome differs from dark"
        );
        if let Some(dir) = std::env::var_os("PRISMATTYC_SIDEBAR_WIDTH_SHOTS") {
            let dir = std::path::PathBuf::from(dir);
            std::fs::create_dir_all(&dir).expect("stills dir");
            for (name, tok, width, collapsed, hot, alpha) in [
                ("expanded-default", &DARK, 256usize, false, false, 0xffu8),
                ("expanded-wide", &DARK, 420, false, false, 0xff),
                ("grip-hover-dark", &DARK, 256, false, true, 0xff),
                ("grip-hover-light", &LIGHT, 256, false, true, 0xff),
                ("collapsed-icons", &DARK, 52, true, false, 0xff),
                ("collapsed-translucent", &DARK, 52, true, true, 140),
                ("expanded-light", &LIGHT, 256, false, false, 0xff),
            ] {
                let (buffer, w, h) = paint_width_frame(tok, width, collapsed, hot, alpha);
                write_still_png(&dir.join(format!("{name}.png")), &buffer, w, h);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn builtin(id: &str) -> &'static Theme {
        crate::theme::builtins()
            .iter()
            .find(|theme| theme.id == id)
            .unwrap_or_else(|| panic!("built-in {id}"))
    }

    fn brief_theme(variant: ThemeVariant) -> &'static Theme {
        builtin(match variant {
            ThemeVariant::Dark => "prismattyc-dark",
            ThemeVariant::Light => "prismattyc-light",
        })
    }

    fn scale(milli: u32) -> ChromeGeom {
        ChromeGeom {
            graphite: true,
            scale_milli: milli,
        }
    }

    fn tab(label: &str, selected: bool) -> TabText {
        TabText {
            label: label.into(),
            meta: None,
            dot: Dot::Idle,
            attention: false,
            selected,
        }
    }

    #[test]
    fn activity_header_rects_cover_the_dot_and_the_status_label() {
        let chrome = scale(1000);
        let slot = Rect::new(10, 20, 400, 200);
        let rects = activity_header_rects(chrome, slot);
        assert_eq!(rects.len(), 2);
        let head = chrome.px(PANE_HEADER_H);
        for rect in &rects {
            assert!(rect.y >= slot.y && rect.y + rect.h <= slot.y + head);
            assert!(rect.x >= slot.x && rect.right() <= slot.right());
        }
        let dot = rects[0];
        let cx = slot.x + chrome.px(HEADER_PAD_X) + chrome.px(HEADER_DOT) / 2;
        let cy = slot.y + head.saturating_sub(1) / 2;
        assert!(dot.contains(cx, cy));
        let widest = [
            PaneStatus::Attention,
            PaneStatus::Mail(999),
            PaneStatus::Unseen,
            PaneStatus::Running,
            PaneStatus::Focused,
        ]
        .into_iter()
        .map(|status| status_width(chrome, status).ceil() as usize)
        .max()
        .unwrap();
        assert!(rects[1].w >= widest + chrome.px(HEADER_PAD_X));
        assert!(activity_header_rects(chrome, Rect::new(0, 0, 20, 10)).is_empty());
    }

    #[test]
    fn design_sizes_follow_the_window_scale() {
        assert_eq!(TABS_BAR_H.px(scale(1000)), 44);
        assert_eq!(TABS_BAR_H.px(scale(2000)), 88);
        assert_eq!(TABS_BAR_H.px(scale(1500)), 66);
    }

    #[test]
    fn token_text_pairs_meet_wcag_aa() {
        for tok in [&DARK, &LIGHT] {
            for (fg, bg) in [
                (tok.text, tok.bar),
                (tok.tab_text, tok.bar),
                (tok.muted, tok.bar),
                (tok.text_strong, tok.tab_active),
                (tok.muted, tok.tab_active),
                (tok.on_attention, tok.attention),
                (tok.muted, tok.field),
                (tok.key_text, tok.key),
            ] {
                assert!(contrast_ratio(fg, bg) >= 4.5, "{fg:?} on {bg:?}");
            }
        }
    }

    /// #145: every Light surface a chip, pill, or bar sits on stays light,
    /// and the active outline is visible against both light bars.
    #[test]
    fn light_chips_and_bars_stay_light_with_a_visible_active_outline() {
        use crate::raster::relative_luminance;
        for fill in [
            LIGHT.bar,
            LIGHT.status_bar,
            LIGHT.ground,
            LIGHT.tab_active,
            LIGHT.chip_active,
            LIGHT.field,
            LIGHT.key,
            LIGHT.tab_hover,
            LIGHT.title_focus,
        ] {
            assert!(
                relative_luminance(fill) > 0.75,
                "{fill:?} reads dark on Light"
            );
        }
        let line = LIGHT
            .tab_active_line
            .expect("Light outlines the active chip");
        assert!(contrast_ratio(line, LIGHT.bar) >= 1.7);
        assert!(contrast_ratio(line, LIGHT.status_bar) >= 1.5);
        assert!(DARK.tab_active_line.is_none(), "Dark is unchanged");
    }

    #[test]
    fn accent_keeps_three_to_one_on_both_bars() {
        for focus in [rgb(0x62a8ff), rgb(0xffd866), rgb(0x4cd18b), rgb(0xff6b6b)] {
            for tok in [&DARK, &LIGHT] {
                assert!(contrast_ratio(accent(tok, focus), tok.bar) >= 3.0);
            }
        }
        assert_eq!(accent(&DARK, rgb(0x62a8ff)), rgb(0x62a8ff));
    }

    #[test]
    fn bar_color_graphite_is_identity_and_cycle_wraps() {
        use crate::config::BarColor;
        use crate::theme::ThemeVariant::{Dark, Light};
        for variant in [Dark, Light] {
            let theme = brief_theme(variant);
            assert_eq!(
                bar_tokens(theme, Some(BarColor::Graphite)),
                *tokens(variant)
            );
            assert_eq!(bar_tokens(theme, None), *tokens(variant));
        }
        let order = [
            Some(BarColor::Graphite),
            Some(BarColor::Harbor),
            Some(BarColor::Moss),
            Some(BarColor::Plum),
        ];
        for (index, preset) in order.iter().enumerate() {
            assert_eq!(step_bar_color(*preset, true, false), order[(index + 1) % 4]);
            assert_eq!(
                step_bar_color(*preset, false, false),
                order[(index + 3) % 4]
            );
        }
        // Unset bars sit on Graphite in the Prismattyc cycle.
        assert_eq!(step_bar_color(None, true, false), order[1]);
        // #160: other themes add their own bars to the cycle.
        let with_theme = [None, order[0], order[1], order[2], order[3]];
        for (index, preset) in with_theme.iter().enumerate() {
            assert_eq!(
                step_bar_color(*preset, true, true),
                with_theme[(index + 1) % 5]
            );
            assert_eq!(
                step_bar_color(*preset, false, true),
                with_theme[(index + 4) % 5]
            );
        }
        assert_eq!(bar_color_name(Some(BarColor::Plum)), "Plum");
        assert_eq!(bar_color_name(None), "Theme");
    }

    #[test]
    fn bar_color_presets_meet_brief_contrast() {
        use crate::config::BarColor;
        use crate::theme::ThemeVariant::{Dark, Light};
        // Brief item 5: tab text ≥6.7:1 on the tabs bar, spaces-bar text
        // ≥4.6:1, and the default-blue accent underline ≥4.1:1.
        let blue = rgb(0x62a8ff);
        for variant in [Dark, Light] {
            for bar in [
                BarColor::Graphite,
                BarColor::Harbor,
                BarColor::Moss,
                BarColor::Plum,
            ] {
                let tok = bar_tokens(brief_theme(variant), Some(bar));
                // The brief states one-decimal ratios; Harbor/Light measures
                // 6.67, which rounds to the claimed 6.7.
                let tab_ratio = contrast_ratio(tok.tab_text, tok.bar);
                assert!(
                    (tab_ratio * 10.0).round() >= 67.0,
                    "{bar:?}/{variant:?}: tab text on tabs bar is {tab_ratio:.2}"
                );
                assert!(
                    contrast_ratio(tok.text, tok.status_bar) >= 4.6,
                    "{bar:?}/{variant:?}: spaces-bar text"
                );
                // The accent algorithm floors at 3:1 (see
                // `accent_keeps_three_to_one_on_both_bars`), so the brief's
                // 4.1 underline claim does not hold even for the default
                // preset; presets must keep the established floor.
                assert!(
                    contrast_ratio(accent(&tok, blue), tok.bar) >= 3.0,
                    "{bar:?}/{variant:?}: accent underline"
                );
            }
        }
    }

    #[test]
    fn bar_color_preset_paints_both_bar_grounds() {
        use crate::config::BarColor;
        use crate::theme::ThemeVariant::Dark;
        // The preset fills reach the painted tabs-bar ground.
        let tabs = vec![tab("grid", true)];
        let chrome = scale(1000);
        let layout = bar_layout(chrome, 1440, 0, "lab", &tabs, "Ctrl Shift P");
        for bar in [BarColor::Harbor, BarColor::Moss, BarColor::Plum] {
            let tok = bar_tokens(brief_theme(Dark), Some(bar));
            let accent = accent(&tok, rgb(0x62a8ff));
            let mut buffer = vec![0u32; 1440 * layout.bar.h as usize];
            paint_tabs_bar(
                &mut buffer,
                1440,
                &BarPaint {
                    layout: &layout,
                    chrome,
                    tok: &tok,
                    accent,
                    hover: None,
                    drop_target: None,
                    bar_alpha: 0xff,
                    editing: None,
                },
            );
            let ground = pack_argb(0xff, tok.bar);
            assert!(
                buffer.contains(&ground),
                "{bar:?} tabs-bar ground paints its preset fill"
            );
        }
    }

    #[test]
    fn chrome_text_skips_status_symbols_the_font_lacks() {
        // Claude Code prefixes its pane title with a status symbol that the
        // chrome font has no glyph for. It must not draw a box or take width.
        let plain = text_width(Face::Regular, 13.0, "Emsso");
        assert_eq!(text_width(Face::Regular, 13.0, "✳Emsso"), plain);
        assert_eq!(text_width(Face::Regular, 13.0, "⠋Emsso"), plain);
        assert!(plain > 0.0);
    }

    #[test]
    fn chrome_font_measures_and_ellipsizes() {
        let wide = text_width(Face::Regular, 13.0, "release-pipeline-build-logs");
        assert!(wide > 100.0);
        let cut = ellipsize(Face::Regular, 13.0, "release-pipeline-build-logs", 60.0);
        assert!(cut.ends_with('…'));
        assert!(text_width(Face::Regular, 13.0, &cut) <= 60.0);
        assert_eq!(ellipsize(Face::Regular, 13.0, "grid", 60.0), "grid");
    }

    #[test]
    fn layout_and_hit_test_agree() {
        let tabs = vec![tab("grid", true), tab("review", false), tab("notes", false)];
        let layout = bar_layout(scale(1000), 1440, 0, "release-lab", &tabs, "Ctrl Shift P");
        assert_eq!(layout.tabs.len(), 3);
        assert!(layout.command.is_some());
        let mid = |r: Rect| (r.x + r.w / 2, r.y + r.h / 2);
        let (x, y) = mid(layout.dropdown);
        assert_eq!(bar_hit(&layout, x, y, false), Some(StripHit::SpaceMenu));
        for (index, slot) in layout.tabs.iter().enumerate() {
            let (x, y) = (slot.chip.x + 4, slot.chip.y + slot.chip.h / 2);
            assert_eq!(
                bar_hit(&layout, x, y, false),
                Some(StripHit::Tab {
                    index,
                    close: false
                })
            );
            let (x, y) = mid(slot.close);
            assert_eq!(
                bar_hit(&layout, x, y, false),
                Some(StripHit::Tab { index, close: true })
            );
        }
        let (x, y) = mid(layout.plus);
        assert_eq!(bar_hit(&layout, x, y, false), Some(StripHit::NewTab));
        let (x, y) = mid(layout.command.unwrap());
        assert_eq!(bar_hit(&layout, x, y, false), Some(StripHit::Command));
        let gear = bar_settings_rect(&layout).expect("wide bar keeps the settings gear");
        let (x, y) = mid(gear);
        assert_eq!(bar_hit(&layout, x, y, false), Some(StripHit::Settings));
        assert_eq!(bar_hit(&layout, 5, 60, false), None, "below the bar");
        // Chips never overlap and stay left of the command field; gear sits right of it.
        let field = layout.command.unwrap();
        for pair in layout.tabs.windows(2) {
            assert!(pair[0].chip.right() <= pair[1].chip.x);
        }
        assert!(layout.plus.right() <= field.x);
        assert!(field.right() < gear.x);
        assert!(gear.right() <= layout.bar.right());
    }

    #[test]
    fn narrow_bar_drops_the_command_field_then_shortens_labels() {
        let tabs: Vec<_> = (0..6)
            .map(|i| tab(&format!("a-very-long-session-name-{i}"), i == 0))
            .collect();
        let wide = bar_layout(scale(1000), 2400, 0, "release-lab", &tabs, "Ctrl Shift P");
        assert!(wide.command.is_some());
        assert_eq!(wide.tabs.len(), 6);
        let narrow = bar_layout(scale(1000), 900, 0, "release-lab", &tabs, "Ctrl Shift P");
        assert!(narrow.command.is_none());
        assert!(narrow.tabs.iter().any(|slot| slot.label.ends_with('…')));
        assert!(narrow.plus.right() <= 900);
    }

    #[test]
    fn retina_layout_doubles_the_bar() {
        let tabs = vec![tab("grid", true)];
        let one = bar_layout(scale(1000), 1440, 0, "lab", &tabs, "Ctrl Shift P");
        let two = bar_layout(scale(2000), 2880, 0, "lab", &tabs, "Ctrl Shift P");
        assert_eq!(two.bar.h, one.bar.h * 2);
        assert!(two.tabs[0].chip.w > one.tabs[0].chip.w * 2 - 4);
    }

    #[test]
    fn ring_sweep_starts_top_left_runs_clockwise_with_even_arc_steps() {
        let sweep = RingSweep::for_slot(Rect::new(0, 0, 100, 60), 8.0);
        // 2*(100-16) + 2*(60-16) + 2*pi*8 ≈ 306 centerline pixels.
        assert!(
            (300..=312).contains(&sweep.len()),
            "arc-length total {}",
            sweep.len()
        );
        let samples = &sweep.samples;
        // Starts at the top-left corner's straight, heading clockwise (+x).
        assert!((samples[0].0 - 8.0).abs() < 0.6 && samples[0].1.abs() < 0.6);
        assert!(samples[10].0 > samples[0].0 && samples[10].1.abs() < 0.6);
        // Even ~1 px steps everywhere, including across the corner arcs.
        let mut worst = 0.0f32;
        for pair in samples.windows(2) {
            let gap = ((pair[1].0 - pair[0].0).powi(2) + (pair[1].1 - pair[0].1).powi(2)).sqrt();
            worst = worst.max(gap);
        }
        assert!(worst <= 1.5, "uneven arc step {worst}");
        // Clockwise order: right edge, then bottom, then left.
        let right = samples
            .iter()
            .position(|&(x, _)| x > 99.0)
            .expect("reaches the right edge");
        let bottom = samples
            .iter()
            .position(|&(_, y)| y > 59.0)
            .expect("reaches the bottom edge");
        let left = samples
            .iter()
            .rposition(|&(x, _)| x < 1.0)
            .expect("returns up the left edge");
        assert!(right < bottom && bottom < left);
        // The loop closes back near the start.
        let last = samples.last().unwrap();
        let home = ((last.0 - 8.0).powi(2) + last.1.powi(2)).sqrt();
        assert!(home < 2.0, "loop closes {last:?}");
    }

    #[test]
    fn sweep_paints_trail_head_and_neutral_remainder() {
        let (w, h) = (140usize, 100usize);
        let slot = Rect::new(10, 10, 100, 60);
        let ground = pack_argb(0xff, DARK.ground);
        let accent = rgb(0x5aa2ff);
        let sweep = RingSweep::for_slot(slot, 8.0);
        let at = |buffer: &[u32], x: usize, y: usize| unpack_rgb(buffer[y * w + x]);

        // Progress zero paints nothing.
        let mut buffer = vec![ground; w * h];
        paint_ring_sweep(&sweep, &mut buffer, w, 0, accent, DARK.cycle_head, true);
        assert!(buffer.iter().all(|&px| px == ground));

        // Quarter sweep: top edge traced, bottom still ground. (Trail
        // stamps blend, so only the solid head hits an exact color.)
        let traced = sweep.len() / 4;
        let mut buffer = vec![ground; w * h];
        paint_ring_sweep(
            &sweep,
            &mut buffer,
            w,
            traced,
            accent,
            DARK.cycle_head,
            true,
        );
        assert_ne!(at(&buffer, 20, 10), DARK.ground, "trail behind the head");
        assert_eq!(at(&buffer, 50, 69), DARK.ground, "remainder stays neutral");
        // The 3 px head box rides the leading edge in the token color.
        let (hx, hy) = sweep.samples[traced - 1];
        let (hx, hy) = (hx.round() as usize, hy.round() as usize);
        assert_eq!(at(&buffer, hx, hy), DARK.cycle_head);
        assert_eq!(at(&buffer, hx.saturating_sub(1), hy), DARK.cycle_head);
        assert_eq!(at(&buffer, hx, hy + 1), DARK.cycle_head);

        // Head off leaves the trail only.
        let mut headless = vec![ground; w * h];
        paint_ring_sweep(
            &sweep,
            &mut headless,
            w,
            traced,
            accent,
            DARK.cycle_head,
            false,
        );
        assert_ne!(at(&headless, hx, hy), DARK.cycle_head);
        assert_ne!(
            at(&headless, 20, 10),
            DARK.ground,
            "trail paints without the head"
        );
    }

    #[test]
    fn pane_chrome_sweep_settles_into_the_static_ring() {
        let (w, h) = (300usize, 200usize);
        let slot = Rect::new(20, 20, 260, 160);
        let accent = rgb(0x5aa2ff);
        let paint = |cycle: Option<f32>| {
            let mut buffer = vec![pack_argb(0xff, DARK.ground); w * h];
            paint_pane_chrome(
                &mut buffer,
                w,
                scale(1000),
                &DARK,
                accent,
                slot,
                rgb(0x121214),
                &PaneHeader {
                    name: "notes",
                    meta: None,
                    dot: Dot::Idle,
                    status: PaneStatus::Focused,
                    focused: true,
                    handle_hover: false,
                    dock: false,
                },
                true,
                cycle,
                true,
            );
            buffer
        };
        let settled = paint(None);
        let mid = paint(Some(0.25));
        assert_ne!(mid, settled, "mid-sweep differs from the settled ring");
        assert_eq!(
            paint(Some(1.0)),
            settled,
            "a completed sweep is the static ring"
        );
    }

    /// Job-only stills for design review (issue #111): set
    /// `PRISMATTYC_DUMP_SWEEP` to a directory to paint the sweep at fixed
    /// progress values plus the settled ring, dark and light. A plain
    /// `cargo test` run never writes.
    #[test]
    fn dump_sweep_stills_for_review() {
        let Some(dir) = std::env::var_os("PRISMATTYC_DUMP_SWEEP") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).expect("stills dir");
        let accent = rgb(0x5aa2ff);
        for (name, tok, surface) in [
            ("dark", &DARK, rgb(0x1b1f26)),
            ("light", &LIGHT, rgb(0xffffff)),
        ] {
            for (still, progress) in [
                ("p000", Some(0.0)),
                ("p025", Some(0.25)),
                ("p050", Some(0.5)),
                ("p075", Some(0.75)),
                ("settled", None),
            ] {
                let (w, h) = (360usize, 240usize);
                let slot = Rect::new(30, 20, 300, 200);
                let mut buffer = vec![pack_argb(0xff, tok.ground); w * h];
                paint_pane_surface(
                    &mut buffer,
                    w,
                    scale(1000),
                    slot,
                    tok.ground,
                    0xff,
                    surface,
                    0xff,
                );
                paint_pane_chrome(
                    &mut buffer,
                    w,
                    scale(1000),
                    tok,
                    accent,
                    slot,
                    surface,
                    &PaneHeader {
                        name: "notes",
                        meta: Some("review"),
                        dot: Dot::Working,
                        status: PaneStatus::Focused,
                        focused: true,
                        handle_hover: false,
                        dock: false,
                    },
                    true,
                    progress,
                    true,
                );
                write_still_png(
                    &dir.join(format!("sweep-{name}-{still}.png")),
                    &buffer,
                    w,
                    h,
                );
            }
        }
    }

    #[test]
    fn pane_chrome_rings_the_focused_pane_and_outlines_the_rest() {
        let (w, h) = (300usize, 200usize);
        let slot = Rect::new(20, 20, 260, 160);
        let accent = rgb(0x5aa2ff);
        let paint = |focused: bool| {
            let mut buffer = vec![pack_argb(0xff, DARK.ground); w * h];
            paint_pane_surface(
                &mut buffer,
                w,
                scale(1000),
                slot,
                DARK.ground,
                0xff,
                rgb(0x121214),
                0xff,
            );
            paint_pane_chrome(
                &mut buffer,
                w,
                scale(1000),
                &DARK,
                accent,
                slot,
                rgb(0x121214),
                &PaneHeader {
                    name: "notes",
                    meta: Some("release-lab"),
                    dot: Dot::Working,
                    status: PaneStatus::decide(false, 0, false, false, focused),
                    focused,
                    handle_hover: false,
                    dock: false,
                },
                true,
                None,
                true,
            );
            buffer
        };
        let top_mid = slot.y * w + slot.x + slot.w / 2;
        let focused = paint(true);
        assert_eq!(
            unpack_rgb(focused[top_mid]),
            accent,
            "ring on the slot edge"
        );
        assert_eq!(
            unpack_rgb(focused[top_mid - w]),
            accent,
            "and one pixel outside"
        );
        // Title row carries the focus tint just inside the ring.
        assert_eq!(
            unpack_rgb(focused[(slot.y + 4) * w + slot.x + slot.w - 4]),
            DARK.title_focus
        );
        let quiet = paint(false);
        assert_eq!(unpack_rgb(quiet[top_mid]), DARK.hairline);
        assert_eq!(
            unpack_rgb(quiet[top_mid - w]),
            DARK.ground,
            "no ring outside"
        );
        // The corner pixel stays ground: the card is rounded.
        assert_eq!(unpack_rgb(quiet[slot.y * w + slot.x]), DARK.ground);
    }

    #[test]
    fn paint_draws_the_active_underline_in_the_accent() {
        let tabs = vec![tab("grid", true), tab("review", false)];
        let layout = bar_layout(scale(1000), 800, 0, "lab", &tabs, "");
        let mut buffer = vec![0u32; 800 * layout.bar.h];
        let accent = rgb(0x5aa2ff);
        paint_tabs_bar(
            &mut buffer,
            800,
            &BarPaint {
                layout: &layout,
                chrome: scale(1000),
                tok: &DARK,
                accent,
                hover: None,
                drop_target: None,
                bar_alpha: 0xff,
                editing: None,
            },
        );
        let chip = layout.tabs[0].chip;
        let y = layout.bar.h - 1;
        let x = chip.x + chip.w / 2;
        assert_eq!(unpack_rgb(buffer[y * 800 + x]), accent);
        // Bar ground in the gap left of the first chip.
        assert_eq!(unpack_rgb(buffer[2 * 800 + 1]), DARK.bar);
    }

    #[test]
    fn side_column_is_220px_at_the_default_width_and_tracks_the_grip() {
        assert_eq!(side_rail_px(scale(1000), 18), 220);
        assert_eq!(side_rail_px(scale(2000), 18), 440);
        assert_eq!(side_rail_px(scale(1000), 36), 440);
        assert_eq!(side_cols_for_px(220.0, 1000, 60), 18);
        assert_eq!(side_cols_for_px(440.0, 2000, 60), 18);
        assert_eq!(side_header_px(scale(1000)), 44);
        assert_eq!(side_chip_px(scale(1000), true), 44);
        assert_eq!(side_chip_px(scale(1000), false), 28);
    }

    #[test]
    fn shift_bar_keeps_hits_on_the_moved_chips() {
        let tabs = vec![tab("grid", true)];
        let layout = shift_bar(bar_layout(scale(1000), 800, 0, "lab", &tabs, ""), 220);
        assert_eq!(layout.bar.x, 220);
        assert_eq!(layout.bar.w, 800);
        let (x, y) = (
            layout.tabs[0].chip.x + 4,
            layout.tabs[0].chip.y + layout.tabs[0].chip.h / 2,
        );
        assert_eq!(
            bar_hit(&layout, x, y, false),
            Some(StripHit::Tab {
                index: 0,
                close: false
            })
        );
        assert_eq!(bar_hit(&layout, 10, y, false), None, "inside the column");
    }

    #[test]
    fn horizontal_rail_hairline_sits_on_the_pane_side() {
        let mut bottom = vec![0u32; 40 * 30];
        paint_rail_bar(&mut bottom, 40, &DARK, Rect::new(0, 0, 40, 30), true, 0xff);
        assert_eq!(
            unpack_rgb(bottom[0]),
            DARK.status_line,
            "bottom bar: line on top"
        );
        assert_eq!(unpack_rgb(bottom[29 * 40]), DARK.status_bar);
        let mut top = vec![0u32; 40 * 30];
        paint_rail_bar(&mut top, 40, &DARK, Rect::new(0, 0, 40, 30), false, 0xff);
        assert_eq!(
            unpack_rgb(top[29 * 40 + 3]),
            DARK.status_line,
            "top bar: line on bottom"
        );
        assert_eq!(unpack_rgb(top[3]), DARK.status_bar);
    }

    #[test]
    fn side_column_paints_header_list_footer_and_an_inner_grip_line() {
        let (w, h) = (220usize, 400usize);
        let mut buffer = vec![pack_argb(0xff, DARK.ground); w * h];
        let chip = SideChip {
            slot: Rect::new(8, 52, 188, 44),
            label: "release-lab",
            panes: "build · review",
            current: true,
            focused: false,
            editing: false,
            hovered: false,
            close_hovered: false,
        };
        paint_side_rail(
            &mut buffer,
            w,
            &SideRailPaint {
                column: Rect::new(0, 0, w, h),
                inner_on_right: true,
                header_h: 44,
                footer_h: 56,
                tok: &DARK,
                accent: rgb(0x5aa2ff),
                chrome: scale(1000),
                alpha: 0xff,
                plus: Some(Rect::new(120, 11, 90, 22)),
                plus_label: "+ New space",
                plus_hovered: false,
                chips: &[chip],
                working: 2,
                attention: 1,
                thumb: Some(Rect::new(206, 80, 8, 40)),
                show_pane_names: true,
            },
        );
        assert_eq!(unpack_rgb(buffer[10 * w + 10]), DARK.status_bar);
        assert_eq!(
            unpack_rgb(buffer[20 * w + (w - 1)]),
            DARK.status_line,
            "grip hairline on the inner edge"
        );
        assert_eq!(
            unpack_rgb(buffer[43 * w + 8]),
            DARK.status_line,
            "header rule"
        );
        // Current chip fill sits inside the rounded rect, not on the corner.
        assert_eq!(unpack_rgb(buffer[70 * w + 40]), DARK.chip_active);
        assert_eq!(unpack_rgb(buffer[(h - 8) * w + 40]), DARK.status_bar);
        let footer_y = h - 24;
        let footer_ink = buffer[footer_y * w + 12..footer_y * w + 180]
            .iter()
            .any(|px| {
                let rgb = unpack_rgb(*px);
                rgb != DARK.status_bar && rgb != DARK.status_line
            });
        assert!(footer_ink, "footer hint is painted");
    }

    use crate::mux::HostGeom;
    use crate::space_rail::{RailSide, SpaceRail};

    /// The ten position boards (bottom/top/left/right/off, dark and light).
    /// Set `PRISMATTYC_GRAPHITE_SHOTS` to a directory to write them. Unset,
    /// this test does not touch the filesystem.
    #[test]
    fn position_boards_write_when_shots_are_requested() {
        let Some(dir) = std::env::var_os("PRISMATTYC_GRAPHITE_SHOTS") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).expect("shot directory");
        let (w, h) = (1280usize, 600usize);
        for (theme, light) in [("dark", false), ("light", true)] {
            for side in [
                RailSide::Bottom,
                RailSide::Top,
                RailSide::Left,
                RailSide::Right,
                RailSide::Off,
            ] {
                let buffer = paint_position_board(w, h, side, light);
                let tok = if light { &LIGHT } else { &DARK };
                let rail_px = shot_geom(side).rail_px;
                let (index, expected) = match side {
                    RailSide::Left => (10 * w + 12, tok.status_bar),
                    RailSide::Right => (10 * w + w - rail_px + 12, tok.status_bar),
                    RailSide::Top => (8 * w + 8, tok.status_bar),
                    RailSide::Bottom | RailSide::Off => (8 * w + 8, tok.bar),
                };
                assert_eq!(unpack_rgb(buffer[index]), expected, "{theme} {side:?}");
                let path = dir.join(format!("{}-{theme}.png", side.as_str()));
                super::super::write_present_png(&path, &buffer, w as u32, h as u32)
                    .unwrap_or_else(|error| panic!("write {}: {error}", path.display()));
            }
        }
    }

    fn shot_chrome() -> ChromeGeom {
        ChromeGeom {
            graphite: true,
            scale_milli: 1000,
        }
    }

    fn shot_geom(side: RailSide) -> HostGeom {
        let chrome = shot_chrome();
        let mut geom = HostGeom::tight(8, 16);
        geom.window_pad = 8;
        geom.rail_side = side;
        geom.chrome = chrome;
        geom.top_chrome_px = TABS_BAR_H.px(chrome);
        geom.rail_px = match side {
            RailSide::Off => 0,
            RailSide::Bottom | RailSide::Top => RAIL_H.px(chrome),
            RailSide::Left | RailSide::Right => side_rail_px(chrome, 18),
        };
        geom
    }

    fn sample_rail() -> SpaceRail {
        let mut rail = SpaceRail::new(Some("release-lab".into()));
        rail.names = [
            "release-lab",
            "build",
            "review",
            "notes",
            "mail",
            "deploy",
            "docs",
            "ci",
            "design",
            "ops",
            "staging",
            "prod",
            "archive",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        rail.live_pane_names
            .insert("release-lab".into(), vec!["build".into(), "review".into()]);
        rail.live_pane_names
            .insert("mail".into(), vec!["inbox".into()]);
        rail.live_pane_names
            .insert("deploy".into(), vec!["ship".into(), "logs".into()]);
        rail
    }

    fn paint_position_board(w: usize, h: usize, side: RailSide, light: bool) -> Vec<u32> {
        let tok = if light { &LIGHT } else { &DARK };
        let focus = if light { rgb(0x2f6fd0) } else { rgb(0x5aa2ff) };
        let accent_color = accent(tok, focus);
        let mut buffer = vec![pack_argb(0xff, tok.ground); w * h];
        paint_shot_panes(&mut buffer, w, h, side, tok, accent_color, light);
        paint_shot_tabs(&mut buffer, w, side, tok, accent_color);
        paint_shot_rail(&mut buffer, w, h, side, tok, accent_color);
        buffer
    }

    fn content_area(side: RailSide, w: usize, h: usize) -> Rect {
        let chrome = shot_chrome();
        let rail_px = shot_geom(side).rail_px;
        let tabs = TABS_BAR_H.px(chrome);
        let left = if side == RailSide::Left { rail_px } else { 0 };
        let right = if side == RailSide::Right {
            w.saturating_sub(rail_px)
        } else {
            w
        };
        let top = if side == RailSide::Top {
            rail_px + tabs
        } else {
            tabs
        };
        let bottom = if side == RailSide::Bottom {
            h.saturating_sub(rail_px)
        } else {
            h
        };
        let pad = 8usize;
        Rect::new(
            left + pad,
            top + pad,
            right.saturating_sub(left).saturating_sub(pad * 2),
            bottom.saturating_sub(top).saturating_sub(pad * 2),
        )
    }

    fn paint_shot_panes(
        buffer: &mut [u32],
        w: usize,
        h: usize,
        side: RailSide,
        tok: &Tokens,
        accent_color: Rgb,
        light: bool,
    ) {
        let area = content_area(side, w, h);
        if area.w < 80 || area.h < 80 {
            return;
        }
        let chrome = shot_chrome();
        let gap = 8usize;
        let pane_w = area.w.saturating_sub(gap) / 2;
        let surface = if light { rgb(0xffffff) } else { rgb(0x181b21) };
        let slots = [
            (
                Rect::new(area.x, area.y, pane_w, area.h),
                "build",
                Dot::Working,
                PaneStatus::decide(false, 0, false, true, true),
                true,
            ),
            (
                Rect::new(area.x + pane_w + gap, area.y, area.w - pane_w - gap, area.h),
                "review",
                Dot::Unseen,
                PaneStatus::decide(false, 0, true, false, false),
                false,
            ),
        ];
        for (slot, name, dot, status, focused) in slots {
            paint_pane_surface(buffer, w, chrome, slot, tok.ground, 0xff, surface, 0xff);
            paint_pane_chrome(
                buffer,
                w,
                chrome,
                tok,
                accent_color,
                slot,
                surface,
                &PaneHeader {
                    name,
                    meta: Some("release-lab"),
                    dot,
                    status,
                    focused,
                    handle_hover: false,
                    dock: false,
                },
                true,
                None,
                true,
            );
        }
    }

    fn paint_shot_tabs(
        buffer: &mut [u32],
        w: usize,
        side: RailSide,
        tok: &Tokens,
        accent_color: Rgb,
    ) {
        let chrome = shot_chrome();
        let geom = shot_geom(side);
        let tabs = vec![
            TabText {
                label: "grid".into(),
                meta: Some("2 panes".into()),
                dot: Dot::Working,
                attention: false,
                selected: true,
            },
            TabText {
                label: "review".into(),
                meta: None,
                dot: Dot::Attention,
                attention: true,
                selected: false,
            },
            TabText {
                label: "notes".into(),
                meta: None,
                dot: Dot::Idle,
                attention: false,
                selected: false,
            },
        ];
        let (origin, bar_w) = match side {
            RailSide::Left => (geom.rail_px, w.saturating_sub(geom.rail_px)),
            RailSide::Right => (0, w.saturating_sub(geom.rail_px)),
            _ => (0, w),
        };
        let layout = shift_bar(
            bar_layout(
                chrome,
                bar_w,
                geom.tab_strip_y(),
                "release-lab",
                &tabs,
                "Ctrl Shift P",
            ),
            origin,
        );
        paint_tabs_bar(
            buffer,
            w,
            &BarPaint {
                layout: &layout,
                chrome,
                tok,
                accent: accent_color,
                hover: None,
                drop_target: None,
                bar_alpha: 0xff,
                editing: None,
            },
        );
    }

    fn paint_shot_rail(
        buffer: &mut [u32],
        w: usize,
        h: usize,
        side: RailSide,
        tok: &Tokens,
        accent_color: Rgb,
    ) {
        if side == RailSide::Off {
            return;
        }
        let chrome = shot_chrome();
        let rail = sample_rail();
        let Some(layout) = rail.layout(shot_geom(side), w, h, true) else {
            return;
        };
        let n = rail.names.len();
        let views = rail.views();
        let bar = Rect::new(layout.x, layout.y, layout.w, layout.h);
        if side.horizontal() {
            paint_rail_bar(buffer, w, tok, bar, side == RailSide::Bottom, 0xff);
            let mut right_most = bar.x;
            for (index, view) in views.iter().enumerate() {
                let Some((x, y, cw, ch)) = layout.chip_bounds(index, n) else {
                    continue;
                };
                let slot = Rect::new(x, y, cw, ch);
                right_most = right_most.max(slot.right());
                if view.plus {
                    paint_rail_button(buffer, w, chrome, tok, slot, RAIL_PLUS, false);
                } else {
                    paint_rail_chip(
                        buffer,
                        w,
                        chrome,
                        tok,
                        accent_color,
                        &RailChip {
                            slot,
                            label: &view.label,
                            current: view.current,
                            focused: view.focused,
                            editing: view.editing.is_some(),
                            hovered: false,
                            close_hovered: false,
                        },
                    );
                }
            }
            if layout.overflow {
                if let Some((x, y, cw, ch)) = layout.chip_bounds(n + 1, n) {
                    let slot = Rect::new(x, y, cw, ch);
                    right_most = right_most.max(slot.right());
                    paint_rail_button(buffer, w, chrome, tok, slot, "All spaces", false);
                }
            }
            paint_rail_status(buffer, w, chrome, tok, bar, right_most, 2, 1);
            return;
        }
        let chips: Vec<SideChip<'_>> = views
            .iter()
            .enumerate()
            .take(n)
            .filter_map(|(index, view)| {
                let (x, y, cw, ch) = layout.chip_bounds(index, n)?;
                Some(SideChip {
                    slot: Rect::new(x, y, cw, ch),
                    label: view.label.as_str(),
                    panes: view.pane_names.as_str(),
                    current: view.current,
                    focused: view.focused,
                    editing: view.editing.is_some(),
                    hovered: false,
                    close_hovered: false,
                })
            })
            .collect();
        paint_side_rail(
            buffer,
            w,
            &SideRailPaint {
                column: bar,
                inner_on_right: side == RailSide::Left,
                header_h: layout.list_top,
                footer_h: layout.list_bottom,
                tok,
                accent: accent_color,
                chrome,
                alpha: 0xff,
                plus: layout
                    .chip_bounds(n, n)
                    .map(|(x, y, cw, ch)| Rect::new(x, y, cw, ch)),
                plus_label: RAIL_PLUS,
                plus_hovered: false,
                chips: &chips,
                working: 2,
                attention: 1,
                thumb: layout.thumb.map(|(x, y, cw, ch)| Rect::new(x, y, cw, ch)),
                show_pane_names: true,
            },
        );
    }
    /// #160: the Prismattyc themes resolve to the brief's tokens exactly,
    /// follow-OS included, and the Graphite preset is their identity.
    #[test]
    fn prismattyc_themes_keep_the_brief_tokens() {
        use crate::theme::resolve_follow_os;
        let follow = builtin("prismattyc");
        for (theme, brief) in [
            (builtin("prismattyc-dark").clone(), &DARK),
            (builtin("prismattyc-light").clone(), &LIGHT),
            (follow.clone(), &DARK),
            (resolve_follow_os(follow, false, None), &DARK),
            (resolve_follow_os(follow, true, None), &LIGHT),
        ] {
            assert!(uses_brief(&theme), "{}", theme.id);
            assert_eq!(theme_tokens(&theme), *brief, "{}", theme.id);
            assert_eq!(bar_tokens(&theme, None), *brief, "{}", theme.id);
        }
    }

    /// #160: a third-party theme paints from its own palette. Pins the
    /// derivation for Japanesque (dark) and Hive Muted Professional Light.
    #[test]
    fn other_themes_derive_graphite_tokens_from_the_theme() {
        let japanesque = builtin("japanesque");
        assert!(!uses_brief(japanesque));
        let tok = theme_tokens(japanesque);
        assert_eq!(tok.bar, japanesque.chrome_bg);
        assert_eq!(tok.text, japanesque.chrome_fg);
        assert_eq!(tok.tab_active, japanesque.tab_active_bg);
        assert_eq!(tok.ground, japanesque.pane_backdrop);
        assert_eq!(tok.panel, japanesque.default_bg);
        assert_eq!(tok.field, japanesque.default_bg);
        assert_eq!(tok.hairline, japanesque.pane_border);
        assert_eq!(tok.working, japanesque.active_badge);
        assert_eq!(tok.unseen, japanesque.unseen_badge);
        assert_eq!(tok.attention, japanesque.attention_badge);
        assert_eq!(tok.variant, graphite_core::ThemeVariant::Dark);
        assert_eq!(tok.tab_active_line, None);
        assert_eq!(tok.cycle_head, DARK.cycle_head, "light cycle stays brand");
        assert_eq!(tok.bar, rgb(0x181818));
        assert_eq!(tok.status_bar, rgb(0x0e0e0e));
        assert_eq!(tok.tab_active, rgb(0x2a2a29));
        assert_eq!(tok.ground, rgb(0x161616));
        assert_eq!(tok.title_focus, rgb(0x222a2f));
        assert_ne!(tok, DARK, "no longer Graphite gray");

        let light = builtin("hive-muted-professional-light");
        let tok = theme_tokens(light);
        assert_eq!(tok.variant, graphite_core::ThemeVariant::Light);
        assert_eq!(tok.bar, light.chrome_bg);
        assert_eq!(tok.panel, light.default_bg);
        assert!(tok.tab_active_line.is_some(), "light chips keep an outline");
        // The theme's own chrome pair is 3.1:1; the derived text is nudged
        // darker until it reads on every bar fill.
        assert!(contrast_ratio(light.chrome_fg, light.chrome_bg) < AA);
        assert_ne!(tok.text, light.chrome_fg);
        for ground in [tok.bar, tok.status_bar, tok.tab_active, tok.chip_active] {
            assert!(contrast_ratio(tok.text, ground) >= AA);
        }
    }

    /// #160: an explicit `bar_color` still repaints both bars on any theme;
    /// unset, the bars follow the theme.
    #[test]
    fn explicit_bar_color_overrides_theme_bars() {
        use crate::config::BarColor;
        let japanesque = builtin("japanesque");
        let own = bar_tokens(japanesque, None);
        assert_eq!(own.bar, japanesque.chrome_bg);
        let harbor = bar_tokens(japanesque, Some(BarColor::Harbor));
        assert_eq!(
            (harbor.bar, harbor.status_bar),
            bar_fills(BarColor::Harbor, ThemeVariant::Dark)
        );
        let graphite = bar_tokens(japanesque, Some(BarColor::Graphite));
        assert_eq!(
            (graphite.bar, graphite.status_bar),
            (DARK.bar, DARK.status_bar)
        );
        assert_eq!(graphite.tab_active, own.tab_active, "only the bars move");
    }

    /// #160: `[theme_overrides]` chrome keys reach Graphite, on a Prismattyc
    /// theme too.
    #[test]
    fn chrome_overrides_reach_graphite() {
        use crate::theme::{apply_overrides, ThemeOverrides};
        for id in ["prismattyc-dark", "japanesque"] {
            let mut theme = builtin(id).clone();
            apply_overrides(
                &mut theme,
                &ThemeOverrides {
                    chrome_bg: Some("#203040".into()),
                    chrome_fg: Some("#f0e0d0".into()),
                    ..ThemeOverrides::default()
                },
            )
            .unwrap();
            assert!(!uses_brief(&theme), "{id}");
            let tok = theme_tokens(&theme);
            assert_eq!(tok.bar, rgb(0x203040), "{id}");
            assert_eq!(tok.text, rgb(0xf0e0d0), "{id}");
        }
    }

    /// #160 item 6: text on derived fills reaches AA on every built-in, and a
    /// theme whose pair is unreadable is nudged until it reads.
    #[test]
    fn derived_text_stays_readable() {
        for theme in crate::theme::builtins() {
            let tok = theme_tokens(theme);
            for (fg, bg) in [
                (tok.text, tok.bar),
                (tok.text, tok.status_bar),
                (tok.tab_text, tok.bar),
                (tok.muted, tok.bar),
                (tok.text_strong, tok.tab_active),
                (tok.text, tok.chip_active),
                (tok.on_attention, tok.attention),
                (tok.key_text, tok.key),
            ] {
                assert!(
                    contrast_ratio(fg, bg) >= AA,
                    "{}: {fg:?} on {bg:?}",
                    theme.id
                );
            }
            assert!(
                contrast_ratio(tok.text, tok.bar) + 0.01 >= contrast_ratio(tok.muted, tok.bar),
                "{}: body text reads at least as strong as muted",
                theme.id
            );
        }
        let mut murky = builtin("japanesque").clone();
        murky.chrome_bg = rgb(0x404040);
        murky.chrome_fg = rgb(0x505050);
        let tok = theme_tokens(&murky);
        assert!(contrast_ratio(tok.text, tok.bar) >= AA);
        assert!(contrast_ratio(tok.muted, tok.bar) >= AA);
    }

    #[test]
    fn handle_tokens_match_the_brief() {
        assert_eq!(DARK.title_hover, rgb(0x252a33));
        assert_eq!(DARK.hover_outline, rgb(0x3d5f8f));
        assert_eq!(LIGHT.title_hover, rgb(0xe2e6eb));
        assert_eq!(LIGHT.hover_outline, rgb(0x9dbbe8));
        for tok in [&DARK, &LIGHT] {
            assert!(
                contrast_ratio(tok.text, tok.title_hover) >= 4.5,
                "name text on the hover fill"
            );
        }
    }

    #[test]
    fn pane_handle_zone_covers_dot_and_name_only() {
        let chrome = scale(1000);
        let slot = Rect::new(8, 40, 400, 200);
        let zone = pane_handle_rect(chrome, slot, "review", PaneStatus::Quiet, false)
            .expect("handle zone");
        assert_eq!(zone.y, slot.y);
        assert_eq!(zone.h, chrome.px(PANE_HEADER_H).min(slot.h));
        assert!(zone.x >= slot.x && zone.right() <= slot.right());
        let dot_cx = slot.x + chrome.px(HEADER_PAD_X) + chrome.px(HEADER_DOT) / 2;
        assert!(zone.contains(dot_cx, slot.y + 1), "dot stays a handle");
        assert!(
            !zone.contains(slot.right() - 2, slot.y + 1),
            "status side is not a handle"
        );
        assert!(
            !zone.contains(zone.x, slot.y + zone.h + 1),
            "zone ends at the header"
        );
        let dot_only =
            pane_handle_rect(chrome, slot, "", PaneStatus::Quiet, false).expect("dot-only zone");
        assert!(dot_only.contains(dot_cx, slot.y + 1));
        assert!(dot_only.w < zone.w, "a name widens the zone");
        assert!(
            pane_handle_rect(
                chrome,
                Rect::new(0, 0, 10, 200),
                "review",
                PaneStatus::Quiet,
                false
            )
            .is_none(),
            "narrow slots have no handle"
        );
    }

    #[test]
    fn pane_chrome_handle_hover_paints_fill_and_outline() {
        let (w, h) = (300usize, 200usize);
        let slot = Rect::new(20, 20, 260, 160);
        let accent = rgb(0x5aa2ff);
        let paint = |handle_hover: bool| {
            let mut buffer = vec![crate::raster::pack_argb(0xff, DARK.ground); w * h];
            paint_pane_chrome(
                &mut buffer,
                w,
                scale(1000),
                &DARK,
                accent,
                slot,
                rgb(0x121214),
                &PaneHeader {
                    name: "notes",
                    meta: None,
                    dot: Dot::Idle,
                    status: PaneStatus::Quiet,
                    focused: false,
                    handle_hover,
                    dock: false,
                },
                false,
                None,
                false,
            );
            buffer
        };
        let rest = paint(false);
        let hovered = paint(true);
        assert_ne!(rest, hovered, "hover must repaint the header");
        let outline = crate::raster::pack_argb(0xff, DARK.hover_outline);
        assert!(
            hovered.contains(&outline),
            "hover outline reaches the frame"
        );
        assert!(!rest.contains(&outline), "rest keeps the hairline");
    }

    /// A floating pane's title row carries a Dock button at its right end,
    /// where hit-testing finds it; other panes and narrow panes have none.
    #[test]
    fn a_floating_pane_title_row_carries_a_dock_button() {
        let chrome = scale(1000);
        let (w, h) = (400usize, 200usize);
        let slot = Rect::new(20, 20, 360, 160);
        let paint = |dock: bool| {
            let mut buffer = vec![crate::raster::pack_argb(0xff, DARK.ground); w * h];
            paint_pane_chrome(
                &mut buffer,
                w,
                chrome,
                &DARK,
                rgb(0x5aa2ff),
                slot,
                rgb(0x121214),
                &PaneHeader {
                    name: "notes",
                    meta: None,
                    dot: Dot::Idle,
                    status: PaneStatus::Running,
                    focused: false,
                    handle_hover: false,
                    dock,
                },
                false,
                None,
                false,
            );
            buffer
        };
        let tiled = paint(false);
        let floating = paint(true);
        let button = pane_dock_rect(chrome, slot).expect("room for the button");
        let head_h = chrome.px(PANE_HEADER_H);
        assert!(button.y >= slot.y && button.y + button.h <= slot.y + head_h);
        assert!(button.right() <= slot.right() && button.x > slot.x + slot.w / 2);
        let fill = crate::raster::pack_argb(0xff, DARK.title_hover);
        let inside = |buffer: &[u32]| {
            (button.y..button.y + button.h)
                .flat_map(|y| (button.x..button.right()).map(move |x| buffer[y * w + x]))
                .filter(|pixel| *pixel == fill)
                .count()
        };
        assert!(
            inside(&floating) > button.w * button.h / 2,
            "the button is painted where it is hit"
        );
        assert_eq!(inside(&tiled), 0, "a tiled pane has no Dock button");
        assert!(
            pane_dock_rect(chrome, Rect::new(0, 0, 90, 160)).is_none(),
            "a narrow pane has no room for it"
        );
    }

    #[test]
    fn drag_helpers_paint_inside_the_frame() {
        let chrome = scale(1000);
        let (w, h) = (800usize, 600usize);
        let mut buffer = vec![0u32; w * h];
        paint_dashed_round_rect(
            &mut buffer,
            w,
            Rect::new(10, 10, 200, 60),
            8.0,
            6.0,
            4.0,
            1.5,
            DARK.hover_outline,
        );
        assert!(buffer.iter().any(|&px| px != 0), "dashes paint");
        paint_dashed_round_rect(
            &mut buffer,
            w,
            Rect::new(0, 0, 2, 2),
            8.0,
            6.0,
            4.0,
            1.5,
            DARK.hover_outline,
        );
        let chip = paint_drag_chip(
            &mut buffer,
            w,
            chrome,
            &DARK,
            Dot::Working,
            "review",
            400,
            300,
        );
        assert!(chip.w > 0 && chip.h > 0);
        assert!(chip.right() <= w && chip.y + chip.h <= h);
        let corner = paint_drag_chip(&mut buffer, w, chrome, &DARK, Dot::Idle, "review", 5, 5);
        assert!(corner.x == 0 && corner.y == 0, "chip clamps into the frame");
        assert!(corner.right() <= w && corner.y + corner.h <= h);
    }

    #[test]
    fn drop_target_highlights_the_tab_or_the_new_tab_slot() {
        let tabs = vec![tab("grid", true), tab("review", false)];
        let layout = bar_layout(scale(1000), 1440, 0, "lab", &tabs, "");
        let paint_with = |drop_target: Option<DropTarget>| {
            let mut buffer = vec![0u32; 1440 * layout.bar.h];
            paint_tabs_bar(
                &mut buffer,
                1440,
                &BarPaint {
                    layout: &layout,
                    chrome: scale(1000),
                    tok: &DARK,
                    accent: rgb(0x5aa2ff),
                    hover: None,
                    drop_target,
                    bar_alpha: 0xff,
                    editing: None,
                },
            );
            buffer
        };
        let plain = paint_with(None);
        let on_tab = paint_with(Some(DropTarget::Tab(1)));
        assert_ne!(plain, on_tab, "drop-on-tab outlines the chip");
        let chip = layout.tabs[1].chip;
        let edge = chip.y * 1440 + chip.x + chip.w / 2;
        assert_eq!(
            unpack_rgb(on_tab[edge]),
            rgb(0x5aa2ff),
            "accent on the chip edge"
        );
        let on_end = paint_with(Some(DropTarget::NewTab));
        assert_ne!(plain, on_end, "drop past + draws the dashed slot");
    }
}

#[cfg(test)]
mod p6_sidebar_overlap_tests {
    use super::{sidebar_hit, Rect, SidebarHit, SidebarHitTargets};

    #[test]
    fn sidebar_hit_thumb_wins_over_an_overlapping_needs_you_badge() {
        let rows = [];
        let needs_you = [(0usize, Rect::new(250, 44, 6, 24))];
        let actions = [Rect::new(0, 0, 0, 0); 3];
        let arrange = [Rect::new(0, 0, 0, 0); 3];
        let targets = SidebarHitTargets {
            rows: &rows,
            needs_you: &needs_you,
            actions: &actions,
            arrange: &arrange,
            thumb: Some(Rect::new(250, 44, 6, 146)),
            tree_fold: Rect::new(0, 0, 0, 0),
            toggle: Rect::new(0, 0, 0, 0),
        };
        assert_eq!(sidebar_hit(&targets, 251, 46), Some(SidebarHit::Thumb));
    }
}
