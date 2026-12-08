//! Graphite treatment for host-owned dialogs and small overlays.
//!
//! Layout and hit-testing for palette rows stay in `raster`; this module owns
//! Graphite's typography, surfaces, and dialog geometry. Classic paths do not
//! call these painters.

use crate::graphite::{self, Face, Rect};
pub(crate) use crate::graphite::{LegendPaint, LegendRun};
use crate::mux::ChromeGeom;
use crate::palette::{PalettePreview, RowControl, RowKind, StatusTone};
use crate::raster::{
    self, FontMetrics, OverlaySurface, PaletteFrame, PaletteLayout, PaletteLine, ThemePickerRow,
};
use crate::theme::Theme;

const PALETTE_RADIUS: f32 = 10.0;
const THEME_DIALOG_W: f32 = 760.0;
const THEME_DIALOG_H: f32 = 460.0;
const THEME_HEADER_H: f32 = 56.0;
const THEME_FOOTER_H: f32 = 52.0;
const THEME_PAD: f32 = 16.0;
const THEME_ROW_H: f32 = 38.0;

#[allow(clippy::too_many_arguments)]
fn draw_text(
    buffer: &mut [u32],
    stride: usize,
    rect: Rect,
    face: Face,
    px: f32,
    text: &str,
    color: [u8; 3],
    clip_x0: usize,
    clip_x1: usize,
) {
    graphite::draw_text(
        buffer,
        stride,
        rect.x as f32,
        rect.y as f32 + rect.h as f32 / 2.0,
        face,
        px,
        text,
        color,
        clip_x0,
        clip_x1,
    );
}

/// The rounded overlay panel, for modals that lay out their own content.
pub(crate) fn modal_panel(
    buffer: &mut [u32],
    stride: usize,
    panel: Rect,
    tok: &graphite::Tokens,
    surface: OverlaySurface,
) {
    draw_panel(buffer, stride, panel, tok, surface);
}

fn draw_panel(
    buffer: &mut [u32],
    stride: usize,
    panel: Rect,
    tok: &graphite::Tokens,
    surface: OverlaySurface,
) {
    let shadow = Rect::new(
        panel.x.saturating_add(4),
        panel.y.saturating_add(6),
        panel.w,
        panel.h,
    );
    raster::paint_overlay_surface_rounded(
        buffer,
        stride,
        shadow.x,
        shadow.y,
        shadow.w,
        shadow.h,
        PALETTE_RADIUS,
        [0, 0, 0],
        OverlaySurface {
            opacity: surface.opacity * 0.22,
            blur_radius: 0,
        },
    );
    graphite::stroke_round_rect(
        buffer,
        stride,
        panel.x as f32,
        panel.y as f32,
        panel.right() as f32,
        panel.y.saturating_add(panel.h) as f32,
        PALETTE_RADIUS,
        1.0,
        tok.hairline,
    );
    let inner = Rect::new(
        panel.x.saturating_add(1),
        panel.y.saturating_add(1),
        panel.w.saturating_sub(2),
        panel.h.saturating_sub(2),
    );
    raster::paint_overlay_surface_rounded(
        buffer,
        stride,
        inner.x,
        inner.y,
        inner.w,
        inner.h,
        PALETTE_RADIUS - 1.0,
        tok.panel,
        surface,
    );
}

/// Slide a centered palette so its top-left sits at `(left, top)` when the
/// panel fits. Otherwise pin it to the nearest edge that stays on screen.
/// Row, chip, and viewport coordinates move with the panel.
fn move_palette_layout(
    layout: &mut PaletteLayout,
    left: usize,
    top: usize,
    window_w: usize,
    window_h: usize,
) {
    let x = left.min(window_w.saturating_sub(layout.panel_w));
    let y = top.min(window_h.saturating_sub(layout.panel_h));
    let dx = x as isize - layout.panel_x as isize;
    let dy = y as isize - layout.panel_y as isize;
    if dx == 0 && dy == 0 {
        return;
    }
    let shift = |value: usize, delta: isize| -> usize {
        if delta >= 0 {
            value.saturating_add(delta as usize)
        } else {
            value.saturating_sub(delta.unsigned_abs())
        }
    };
    layout.panel_x = shift(layout.panel_x, dx);
    layout.panel_y = shift(layout.panel_y, dy);
    for row in &mut layout.rows {
        row.y = shift(row.y, dy);
    }
    for chip in &mut layout.filter_chips {
        chip.x = shift(chip.x, dx);
        chip.y = shift(chip.y, dy);
    }
    layout.list_viewport.x = shift(layout.list_viewport.x, dx);
    layout.list_viewport.y = shift(layout.list_viewport.y, dy);
    if let Some(bounds) = layout.query_bounds.as_mut() {
        bounds.x = shift(bounds.x, dx);
        bounds.y = shift(bounds.y, dy);
    }
    if let Some(detail_y) = layout.detail_y.as_mut() {
        *detail_y = shift(*detail_y, dy);
    }
    if let Some(sb) = layout.scrollbar.as_mut() {
        sb.track.x = shift(sb.track.x, dx);
        sb.track.y = shift(sb.track.y, dy);
        sb.thumb.x = shift(sb.thumb.x, dx);
        sb.thumb.y = shift(sb.thumb.y, dy);
    }
}

/// Pixel width the label column wants: the longest regular row label, or the panel's
/// fixed widest label.
pub(crate) fn palette_label_width(frame: &PaletteFrame<'_>, chrome: ChromeGeom, px: f32) -> usize {
    match frame.layout_mode {
        raster::PaletteLayoutMode::FixedPanel { widest_label } => {
            graphite::text_width(Face::Regular, px, widest_label).ceil() as usize
        }
        _ => frame
            .sections
            .iter()
            .flat_map(|section| section.rows)
            .filter(|row| !row.full_width)
            .map(|row| graphite::text_width(Face::Regular, px, &row.name).ceil() as usize)
            .max()
            .unwrap_or(chrome.px(190.0)),
    }
}

fn palette_row_name_width(full_width: bool, natural_width: usize, available: usize) -> usize {
    if full_width {
        available
    } else {
        natural_width.min(available)
    }
}

fn wrap_graphite_lines(
    face: Face,
    font_px: f32,
    text: &str,
    max_px: f32,
    max_lines: usize,
) -> Vec<String> {
    if max_lines == 0 || max_px <= 0.0 {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let mut rest = text.trim();
    while !rest.is_empty() && lines.len() < max_lines {
        if graphite::text_width(face, font_px, rest) <= max_px {
            lines.push(rest.to_owned());
            break;
        }
        if lines.len() + 1 == max_lines {
            lines.push(graphite::ellipsize(face, font_px, rest, max_px));
            break;
        }
        let mut cut = 0;
        for (idx, ch) in rest.char_indices() {
            if ch != ' ' {
                continue;
            }
            if graphite::text_width(face, font_px, &rest[..idx]) <= max_px {
                cut = idx;
            } else {
                break;
            }
        }
        if cut == 0 {
            lines.push(graphite::ellipsize(face, font_px, rest, max_px));
            break;
        }
        lines.push(rest[..cut].to_owned());
        rest = rest[cut..].trim_start();
    }
    lines
}

fn menu_row_label(text: &str, max_px: f32, font_px: f32) -> String {
    if graphite::text_width(Face::Regular, font_px, text) <= max_px {
        return text.to_owned();
    }
    let is_version = |suffix: &str| {
        let core = suffix
            .trim_start_matches('v')
            .split(['-', '+'])
            .next()
            .unwrap_or_default();
        core.split('.').count() >= 2
            && core
                .split('.')
                .all(|part| !part.is_empty() && part.chars().all(|ch| ch.is_ascii_digit()))
    };
    let (prefix, separator, suffix) = if let Some((prefix, suffix)) = text.rsplit_once('/') {
        (prefix, "…/", suffix)
    } else if let Some((prefix, suffix)) = text.rsplit_once(' ') {
        if is_version(suffix) {
            (prefix, " … ", suffix)
        } else {
            return graphite::ellipsize(Face::Regular, font_px, text, max_px);
        }
    } else {
        return graphite::ellipsize(Face::Regular, font_px, text, max_px);
    };

    let suffix_width = graphite::text_width(Face::Regular, font_px, separator)
        + graphite::text_width(Face::Regular, font_px, suffix);
    if suffix_width >= max_px {
        return graphite::ellipsize(Face::Regular, font_px, text, max_px);
    }
    let mut head = graphite::ellipsize(Face::Regular, font_px, prefix, max_px - suffix_width);
    if head.ends_with('…') {
        head.pop();
    }
    format!("{head}{separator}{suffix}")
}

/// Text area of one non-focusable palette line.
struct InfoGeom {
    text_x: usize,
    text_y: usize,
    text_right: usize,
    cell_h: usize,
    name_w: usize,
    px: f32,
    small_px: f32,
}

/// A status badge (tinted pill with a dot) and its line, or a detail line:
/// a muted label with its value, or muted explanation across the row. No
/// selection or hover is ever drawn here.
fn paint_info_row(
    buffer: &mut [u32],
    width: usize,
    tok: &graphite::Tokens,
    chrome: ChromeGeom,
    row: &crate::palette::PaletteRow,
    at: InfoGeom,
) {
    let pad = chrome.px(10.0);
    let left = at.text_x.saturating_add(pad);
    let right = at.text_right.saturating_sub(pad);
    match row.kind {
        RowKind::Status(tone) => {
            let ink = match tone {
                StatusTone::Good => tok.working,
                StatusTone::Notice => tok.unseen,
                StatusTone::Failed => tok.attention,
            };
            let dot = chrome.px(7.0).max(5);
            let gap = chrome.px(6.0);
            let text_w =
                graphite::text_width(Face::SemiBold, at.small_px, &row.name).ceil() as usize;
            let pill_h = at.cell_h.saturating_add(chrome.px(4.0));
            let pill_w = text_w + dot + gap + pad * 2;
            let pill = Rect::new(
                at.text_x,
                at.text_y
                    .saturating_add(at.cell_h / 2)
                    .saturating_sub(pill_h / 2),
                pill_w,
                pill_h,
            );
            let tint = raster::mix_rgb(tok.panel, ink, 52);
            graphite::fill_round_rect(buffer, width, pill, pill_h as f32 / 2.0, tint, 255);
            graphite::fill_round_rect(
                buffer,
                width,
                Rect::new(
                    pill.x + pad,
                    (pill.y + pill.h / 2).saturating_sub(dot / 2),
                    dot,
                    dot,
                ),
                dot as f32 / 2.0,
                ink,
                255,
            );
            let label_x = pill.x + pad + dot + gap;
            draw_text(
                buffer,
                width,
                Rect::new(label_x, at.text_y, text_w, at.cell_h),
                Face::SemiBold,
                at.small_px,
                &row.name,
                ink,
                label_x,
                pill.right(),
            );
            let line_x = pill.right().saturating_add(chrome.px(12.0));
            let line = graphite::ellipsize(
                Face::Regular,
                at.px,
                &row.describe,
                at.text_right.saturating_sub(line_x) as f32,
            );
            draw_text(
                buffer,
                width,
                Rect::new(
                    line_x,
                    at.text_y,
                    at.text_right.saturating_sub(line_x),
                    at.cell_h,
                ),
                Face::Regular,
                at.px,
                &line,
                tok.text,
                line_x,
                at.text_right,
            );
        }
        _ if row.name.is_empty() => {
            // Continues the description of the action above, in its column.
            let value_x = at
                .text_x
                .saturating_add(at.name_w)
                .saturating_add(chrome.px(14.0));
            draw_text(
                buffer,
                width,
                Rect::new(
                    value_x,
                    at.text_y,
                    at.text_right.saturating_sub(value_x),
                    at.cell_h,
                ),
                Face::Regular,
                at.small_px,
                &graphite::ellipsize(
                    Face::Regular,
                    at.small_px,
                    &row.describe,
                    at.text_right.saturating_sub(value_x) as f32,
                ),
                tok.muted,
                value_x,
                at.text_right,
            );
        }
        _ if row.full_width || row.describe.is_empty() => {
            draw_text(
                buffer,
                width,
                Rect::new(left, at.text_y, right.saturating_sub(left), at.cell_h),
                Face::Regular,
                at.small_px,
                &graphite::ellipsize(
                    Face::Regular,
                    at.small_px,
                    &row.name,
                    right.saturating_sub(left) as f32,
                ),
                tok.muted,
                left,
                right,
            );
        }
        _ => {
            let label_w = at.name_w.min(right.saturating_sub(left));
            draw_text(
                buffer,
                width,
                Rect::new(left, at.text_y, label_w, at.cell_h),
                Face::Regular,
                at.small_px,
                &menu_row_label(&row.name, label_w as f32, at.small_px),
                tok.muted,
                left,
                left.saturating_add(label_w),
            );
            let value_x = left.saturating_add(label_w).saturating_add(chrome.px(14.0));
            draw_text(
                buffer,
                width,
                Rect::new(value_x, at.text_y, right.saturating_sub(value_x), at.cell_h),
                Face::Regular,
                at.px,
                &menu_row_label(&row.describe, right.saturating_sub(value_x) as f32, at.px),
                tok.text_strong,
                value_x,
                right,
            );
        }
    }
}

fn row_control_width(
    control: &RowControl,
    chrome: ChromeGeom,
    px: f32,
    pill_h: usize,
    max_w: usize,
) -> (usize, bool) {
    match control {
        RowControl::Toggle { .. } => {
            let label_w = graphite::text_width(Face::SemiBold, px, "OFF").ceil() as usize;
            let w = chrome.px(56.0).max(
                label_w
                    .saturating_add(pill_h)
                    .saturating_add(chrome.px(12.0)),
            );
            (w, false)
        }
        RowControl::Segmented { options, active } => {
            let seg_pad = chrome.px(7.0).max(5);
            let full_w: usize = options
                .iter()
                .map(|option| {
                    (graphite::text_width(Face::SemiBold, px, option).ceil() as usize)
                        .saturating_add(seg_pad.saturating_mul(2))
                })
                .sum::<usize>()
                .saturating_add(2);
            if full_w <= max_w {
                (full_w, false)
            } else {
                let active_label = active
                    .and_then(|i| options.get(i))
                    .map(String::as_str)
                    .unwrap_or("default");
                let compact_text = format!("‹ {active_label} ›");
                let compact_w = (graphite::text_width(Face::SemiBold, px, &compact_text).ceil()
                    as usize)
                    .saturating_add(seg_pad.saturating_mul(2))
                    .saturating_add(2);
                (compact_w, true)
            }
        }
        RowControl::Stepper { value } => {
            let btn_w = chrome.px(20.0).max(16);
            let val_w = (graphite::text_width(Face::Mono, px, value).ceil() as usize)
                .saturating_add(chrome.px(12.0))
                .max(chrome.px(32.0));
            (
                btn_w
                    .saturating_mul(2)
                    .saturating_add(val_w)
                    .saturating_add(2),
                false,
            )
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_row_control(
    buffer: &mut [u32],
    stride: usize,
    rect: Rect,
    control: &RowControl,
    compact: bool,
    selected: bool,
    chrome: ChromeGeom,
    px: f32,
    accent: [u8; 3],
    tok: &graphite::Tokens,
) {
    if rect.w < 4 || rect.h < 4 {
        return;
    }
    let clip_x0 = rect.x;
    let clip_x1 = rect.x.saturating_add(rect.w);
    match control {
        RowControl::Toggle { on } => {
            let radius = rect.h as f32 / 2.0;
            let dot_d = rect.h.saturating_sub(6).max(6);
            let dot_y = rect.y.saturating_add(rect.h.saturating_sub(dot_d) / 2);
            if *on {
                let ink = raster::contrast_ink(accent);
                graphite::fill_round_rect(buffer, stride, rect, radius, accent, 255);
                let dot_x = rect
                    .x
                    .saturating_add(rect.w)
                    .saturating_sub(dot_d.saturating_add(3));
                graphite::fill_round_rect(
                    buffer,
                    stride,
                    Rect::new(dot_x, dot_y, dot_d, dot_d),
                    dot_d as f32 / 2.0,
                    ink,
                    255,
                );
                let label_w = graphite::text_width(Face::SemiBold, px, "ON").ceil() as usize;
                let text_area_w = dot_x.saturating_sub(rect.x.saturating_add(2));
                let text_x = rect
                    .x
                    .saturating_add(2)
                    .saturating_add(text_area_w.saturating_sub(label_w) / 2);
                draw_text(
                    buffer,
                    stride,
                    Rect::new(text_x, rect.y, label_w.max(1), rect.h),
                    Face::SemiBold,
                    px,
                    "ON",
                    ink,
                    clip_x0,
                    clip_x1,
                );
            } else {
                graphite::fill_round_rect(buffer, stride, rect, radius, tok.field_line, 255);
                graphite::fill_round_rect(
                    buffer,
                    stride,
                    Rect::new(
                        rect.x + 1,
                        rect.y + 1,
                        rect.w.saturating_sub(2),
                        rect.h.saturating_sub(2),
                    ),
                    (radius - 1.0).max(1.0),
                    tok.field,
                    255,
                );
                let dot_x = rect.x.saturating_add(3);
                graphite::fill_round_rect(
                    buffer,
                    stride,
                    Rect::new(dot_x, dot_y, dot_d, dot_d),
                    dot_d as f32 / 2.0,
                    tok.muted,
                    255,
                );
                let label_w = graphite::text_width(Face::SemiBold, px, "OFF").ceil() as usize;
                let text_start = dot_x.saturating_add(dot_d);
                let text_area_w = clip_x1.saturating_sub(text_start.saturating_add(2));
                let text_x = text_start.saturating_add(text_area_w.saturating_sub(label_w) / 2);
                draw_text(
                    buffer,
                    stride,
                    Rect::new(text_x, rect.y, label_w.max(1), rect.h),
                    Face::SemiBold,
                    px,
                    "OFF",
                    if selected { tok.text } else { tok.muted },
                    clip_x0,
                    clip_x1,
                );
            }
        }
        RowControl::Segmented { options, active } => {
            graphite::fill_round_rect(buffer, stride, rect, 6.0, tok.field_line, 255);
            graphite::fill_round_rect(
                buffer,
                stride,
                Rect::new(
                    rect.x + 1,
                    rect.y + 1,
                    rect.w.saturating_sub(2),
                    rect.h.saturating_sub(2),
                ),
                5.0,
                tok.field,
                255,
            );
            let seg_pad = chrome.px(7.0).max(5);
            if compact {
                let active_label = active
                    .and_then(|i| options.get(i))
                    .map(String::as_str)
                    .unwrap_or("default");
                let text = format!("‹ {active_label} ›");
                let text_w = graphite::text_width(Face::SemiBold, px, &text).ceil() as usize;
                let text_x = rect.x.saturating_add(rect.w.saturating_sub(text_w) / 2);
                draw_text(
                    buffer,
                    stride,
                    Rect::new(text_x, rect.y, text_w.max(1), rect.h),
                    Face::SemiBold,
                    px,
                    &text,
                    if selected { tok.text_strong } else { tok.text },
                    clip_x0,
                    clip_x1,
                );
                return;
            }
            let mut seg_x = rect.x.saturating_add(1);
            for (idx, option) in options.iter().enumerate() {
                let label_w = graphite::text_width(Face::SemiBold, px, option).ceil() as usize;
                let seg_w = label_w.saturating_add(seg_pad.saturating_mul(2));
                let is_active = *active == Some(idx);
                if idx > 0 && !is_active && *active != Some(idx - 1) {
                    graphite::fill_round_rect(
                        buffer,
                        stride,
                        Rect::new(seg_x, rect.y + 4, 1, rect.h.saturating_sub(8)),
                        0.0,
                        tok.hairline,
                        255,
                    );
                }
                if is_active {
                    graphite::fill_round_rect(
                        buffer,
                        stride,
                        Rect::new(
                            seg_x.saturating_add(1),
                            rect.y.saturating_add(2),
                            seg_w.saturating_sub(2),
                            rect.h.saturating_sub(4),
                        ),
                        4.0,
                        accent,
                        255,
                    );
                }
                let drawn_face = if is_active {
                    Face::SemiBold
                } else {
                    Face::Regular
                };
                let drawn_w = graphite::text_width(drawn_face, px, option).ceil() as usize;
                let text_x = seg_x.saturating_add(seg_w.saturating_sub(drawn_w) / 2);
                draw_text(
                    buffer,
                    stride,
                    Rect::new(text_x, rect.y, drawn_w.max(1), rect.h),
                    drawn_face,
                    px,
                    option,
                    if is_active {
                        raster::contrast_ink(accent)
                    } else if selected {
                        tok.text
                    } else {
                        tok.muted
                    },
                    clip_x0,
                    clip_x1,
                );
                seg_x = seg_x.saturating_add(seg_w);
            }
        }
        RowControl::Stepper { value } => {
            graphite::fill_round_rect(buffer, stride, rect, 6.0, tok.field_line, 255);
            graphite::fill_round_rect(
                buffer,
                stride,
                Rect::new(
                    rect.x + 1,
                    rect.y + 1,
                    rect.w.saturating_sub(2),
                    rect.h.saturating_sub(2),
                ),
                5.0,
                tok.field,
                255,
            );
            let btn_w = chrome.px(20.0).max(16);
            let left_x = rect.x.saturating_add(1);
            let right_x = clip_x1.saturating_sub(btn_w.saturating_add(1));
            let val_x = left_x.saturating_add(btn_w);
            let val_w = right_x.saturating_sub(val_x);
            graphite::fill_round_rect(
                buffer,
                stride,
                Rect::new(val_x, rect.y + 3, 1, rect.h.saturating_sub(6)),
                0.0,
                tok.field_line,
                255,
            );
            graphite::fill_round_rect(
                buffer,
                stride,
                Rect::new(right_x, rect.y + 3, 1, rect.h.saturating_sub(6)),
                0.0,
                tok.field_line,
                255,
            );
            let sym_color = if selected { tok.text } else { tok.muted };
            let minus_w = graphite::text_width(Face::SemiBold, px, "−").ceil() as usize;
            draw_text(
                buffer,
                stride,
                Rect::new(
                    left_x.saturating_add(btn_w.saturating_sub(minus_w) / 2),
                    rect.y,
                    minus_w.max(1),
                    rect.h,
                ),
                Face::SemiBold,
                px,
                "−",
                sym_color,
                clip_x0,
                clip_x1,
            );
            let plus_w = graphite::text_width(Face::SemiBold, px, "+").ceil() as usize;
            draw_text(
                buffer,
                stride,
                Rect::new(
                    right_x.saturating_add(btn_w.saturating_sub(plus_w) / 2),
                    rect.y,
                    plus_w.max(1),
                    rect.h,
                ),
                Face::SemiBold,
                px,
                "+",
                sym_color,
                clip_x0,
                clip_x1,
            );
            let text_w = graphite::text_width(Face::Mono, px, value).ceil() as usize;
            let text_x = val_x.saturating_add(val_w.saturating_sub(text_w) / 2);
            draw_text(
                buffer,
                stride,
                Rect::new(text_x, rect.y, text_w.max(1), rect.h),
                Face::Mono,
                px,
                value,
                if selected { tok.text_strong } else { tok.text },
                val_x.saturating_add(2),
                right_x.saturating_sub(2),
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_detail_preview(
    buffer: &mut [u32],
    stride: usize,
    rect: Rect,
    preview: &PalettePreview,
    chrome: ChromeGeom,
    px: f32,
    small_px: f32,
    cell_h: usize,
    tok: &graphite::Tokens,
) {
    graphite::fill_round_rect(buffer, stride, rect, 6.0, tok.field, 255);
    graphite::fill_round_rect(
        buffer,
        stride,
        Rect::new(rect.x, rect.y, rect.w, 1),
        0.0,
        tok.field_line,
        255,
    );
    let pad_x = chrome.px(10.0);
    let inner_x = rect.x.saturating_add(pad_x);
    let inner_w = rect.w.saturating_sub(pad_x.saturating_mul(2));
    let clip_right = inner_x.saturating_add(inner_w);
    match preview {
        PalettePreview::FontSpecimen { label, specimen } => {
            let caption = graphite::ellipsize(Face::SemiBold, small_px, label, inner_w as f32);
            draw_text(
                buffer,
                stride,
                Rect::new(inner_x, rect.y + 3, inner_w, cell_h),
                Face::SemiBold,
                small_px,
                &caption,
                tok.muted,
                inner_x,
                clip_right,
            );
            let sample = graphite::ellipsize(Face::Mono, px, specimen, inner_w as f32);
            draw_text(
                buffer,
                stride,
                Rect::new(
                    inner_x,
                    rect.y + cell_h + 6,
                    inner_w,
                    rect.h.saturating_sub(cell_h + 8),
                ),
                Face::Mono,
                px,
                &sample,
                tok.text_strong,
                inner_x,
                clip_right,
            );
        }
        PalettePreview::ColorSwatches { label, swatches } => {
            if rect.h < cell_h.saturating_mul(2).saturating_add(8) {
                // Compact single-row strip: caption on left, live swatches on right.
                let caption_max_w = inner_w / 3;
                let caption =
                    graphite::ellipsize(Face::SemiBold, small_px, label, caption_max_w as f32);
                let caption_w =
                    graphite::text_width(Face::SemiBold, small_px, &caption).ceil() as usize;
                draw_text(
                    buffer,
                    stride,
                    Rect::new(inner_x, rect.y, caption_w.max(1), rect.h),
                    Face::SemiBold,
                    small_px,
                    &caption,
                    tok.muted,
                    inner_x,
                    inner_x.saturating_add(caption_max_w),
                );
                if swatches.is_empty() {
                    return;
                }
                let start_x = inner_x
                    .saturating_add(caption_w)
                    .saturating_add(chrome.px(12.0));
                let avail_w = clip_right.saturating_sub(start_x);
                let gap = chrome.px(4.0).max(3);
                let count = swatches.len();
                let swatch_w =
                    (avail_w.saturating_sub(gap.saturating_mul(count.saturating_sub(1))) / count)
                        .clamp(10, chrome.px(32.0).max(18));
                let swatch_h = rect.h.saturating_sub(8).clamp(10, 18);
                let swatch_y = rect.y.saturating_add(rect.h.saturating_sub(swatch_h) / 2);
                let mut cursor_x = start_x;
                for (rgb, _) in swatches {
                    if cursor_x.saturating_add(swatch_w) > clip_right {
                        break;
                    }
                    graphite::fill_round_rect(
                        buffer,
                        stride,
                        Rect::new(cursor_x, swatch_y, swatch_w, swatch_h),
                        3.0,
                        tok.field_line,
                        255,
                    );
                    if swatch_w > 2 && swatch_h > 2 {
                        graphite::fill_round_rect(
                            buffer,
                            stride,
                            Rect::new(cursor_x + 1, swatch_y + 1, swatch_w - 2, swatch_h - 2),
                            2.0,
                            *rgb,
                            255,
                        );
                    }
                    cursor_x = cursor_x.saturating_add(swatch_w).saturating_add(gap);
                }
                return;
            }
            let caption = graphite::ellipsize(Face::SemiBold, small_px, label, inner_w as f32);
            draw_text(
                buffer,
                stride,
                Rect::new(inner_x, rect.y + 3, inner_w, cell_h),
                Face::SemiBold,
                small_px,
                &caption,
                tok.muted,
                inner_x,
                clip_right,
            );
            if swatches.is_empty() {
                return;
            }
            let gap = chrome.px(6.0).max(4);
            let count = swatches.len();
            let slot_w =
                inner_w.saturating_sub(gap.saturating_mul(count.saturating_sub(1))) / count;
            let swatch_w = slot_w.clamp(14, chrome.px(56.0).max(24));
            let swatch_h = cell_h.saturating_sub(2).clamp(12, 22);
            let swatch_y = rect.y.saturating_add(cell_h).saturating_add(6);
            let label_y = swatch_y.saturating_add(swatch_h).saturating_add(2);
            let mut cursor_x = inner_x;
            for (rgb, name) in swatches {
                if cursor_x.saturating_add(swatch_w) > clip_right {
                    break;
                }
                graphite::fill_round_rect(
                    buffer,
                    stride,
                    Rect::new(cursor_x, swatch_y, swatch_w, swatch_h),
                    4.0,
                    tok.field_line,
                    255,
                );
                if swatch_w > 2 && swatch_h > 2 {
                    graphite::fill_round_rect(
                        buffer,
                        stride,
                        Rect::new(cursor_x + 1, swatch_y + 1, swatch_w - 2, swatch_h - 2),
                        3.0,
                        *rgb,
                        255,
                    );
                }
                if label_y.saturating_add(cell_h / 2) < rect.y.saturating_add(rect.h) {
                    let tiny_px = (small_px * 0.82).max(9.0);
                    let short = graphite::ellipsize(Face::Mono, tiny_px, name, swatch_w as f32);
                    let lw = graphite::text_width(Face::Mono, tiny_px, &short).ceil() as usize;
                    let lx = cursor_x.saturating_add(swatch_w.saturating_sub(lw) / 2);
                    draw_text(
                        buffer,
                        stride,
                        Rect::new(lx, label_y, lw.max(1), cell_h.min(14)),
                        Face::Mono,
                        tiny_px,
                        &short,
                        tok.muted,
                        cursor_x,
                        cursor_x.saturating_add(swatch_w),
                    );
                }
                cursor_x = cursor_x.saturating_add(swatch_w).saturating_add(gap);
            }
        }
    }
}

/// Paint the shared fixed-height palette geometry with Graphite tokens.
///
/// `anchor`, when set, places the panel's top-left at that point instead of
/// centering it. The Space dropdown passes the point just under its chip.
#[allow(clippy::too_many_arguments)]
pub(crate) fn palette(
    font: &FontMetrics,
    tok: &graphite::Tokens,
    chrome: ChromeGeom,
    focus_rgb: [u8; 3],
    frame: &PaletteFrame<'_>,
    surface: OverlaySurface,
    buffer: &mut [u32],
    width: usize,
    height: usize,
    hovered_filter: Option<usize>,
    anchor: Option<(usize, usize)>,
) -> Option<PaletteLayout> {
    let mut layout = raster::palette_layout(font, frame, width, height)?;
    if let Some((left, top)) = anchor {
        move_palette_layout(&mut layout, left, top, width, height);
    }
    let accent = graphite::accent(tok, focus_rgb);
    let x = layout.panel_x;
    let y = layout.panel_y;
    let right = x.saturating_add(layout.panel_w);
    let bottom = y.saturating_add(layout.panel_h);
    let cell_w = font.cell_w.max(1);
    let cell_h = font.cell_h.max(1);
    let inset = cell_w.saturating_mul(layout.geom.inset_cells);
    let text_x = x.saturating_add(inset);
    let text_right = right.saturating_sub(inset);
    let px = chrome.px(13.0).max(10) as f32;
    let small_px = chrome.px(11.0).max(9) as f32;
    let mut natural_name_width = palette_label_width(frame, chrome, px);
    if matches!(frame.layout_mode, raster::PaletteLayoutMode::FixedSize) {
        // Same stable name column the cell painter uses, in pixels.
        natural_name_width = layout.geom.name_cells.saturating_mul(cell_w);
    }

    draw_panel(
        buffer,
        width,
        Rect::new(x, y, layout.panel_w, layout.panel_h),
        tok,
        surface,
    );

    let blank = if layout.geom.compact { 0 } else { cell_h };
    let mut row_y = y.saturating_add(cell_h / 2);
    if let Some(query) = frame.query {
        let query_rect = Rect::new(
            text_x,
            row_y,
            text_right.saturating_sub(text_x),
            layout.geom.query_h_px,
        );
        graphite::fill_round_rect(buffer, width, query_rect, 6.0, tok.field, 255);
        let field_line = Rect::new(query_rect.x, query_rect.y, query_rect.w, 1);
        let rule = if frame.query_focused {
            accent
        } else {
            tok.field_line
        };
        graphite::fill_round_rect(buffer, width, field_line, 0.0, rule, 255);
        let value = if frame.query_focused {
            format!("Search  {query}|")
        } else {
            format!("Search  {query}")
        };
        draw_text(
            buffer,
            width,
            Rect::new(
                query_rect.x.saturating_add(chrome.px(10.0)),
                query_rect.y,
                query_rect.w.saturating_sub(chrome.px(20.0)),
                query_rect.h,
            ),
            Face::Regular,
            px,
            &value,
            tok.text_strong,
            query_rect.x,
            query_rect.right(),
        );
        row_y = row_y
            .saturating_add(layout.geom.query_h_px)
            .saturating_add(blank);
    }

    if let Some((labels, selected_chip)) = frame.chips {
        let hint = "←/→ filter";
        let hint_w = graphite::text_width(Face::Mono, small_px, hint).ceil() as usize;
        let hint_x = text_right.saturating_sub(hint_w);
        let chip_pad = chrome.px(10.0).max(8);
        let chip_gap = chrome.px(6.0).max(4);
        // Keep the rows reserved by the shared layout so painting and hit testing agree.
        for row in layout.filter_chips.chunk_by_mut(|a, b| a.y == b.y) {
            let mut cursor_x = row[0].x;
            for chip in row {
                let label = labels[chip.index];
                let label_w = graphite::text_width(Face::Regular, small_px, label).ceil() as usize;
                chip.x = cursor_x;
                chip.width = chip
                    .width
                    .min(label_w.saturating_add(chip_pad.saturating_mul(2)));
                cursor_x = cursor_x
                    .saturating_add(chip.width)
                    .saturating_add(chip_gap.min(cell_w));
            }
        }
        for chip in &layout.filter_chips {
            let Some(label) = labels.get(chip.index) else {
                continue;
            };
            let selected = chip.index == selected_chip;
            let hovered = hovered_filter == Some(chip.index);
            let fill = if selected {
                tok.tab_active
            } else if hovered {
                tok.tab_hover
            } else {
                tok.bar
            };
            if selected || hovered {
                graphite::fill_round_rect(
                    buffer,
                    width,
                    Rect::new(chip.x, chip.y, chip.width, chip.height),
                    6.0,
                    fill,
                    255,
                );
            }
            let label_w = graphite::text_width(Face::Regular, small_px, label).ceil() as usize;
            let label_x = chip
                .x
                .saturating_add(chip.width.saturating_sub(label_w) / 2);
            draw_text(
                buffer,
                width,
                Rect::new(label_x, chip.y, label_w.max(1), chip.height),
                Face::Regular,
                small_px,
                label,
                if selected { tok.text_strong } else { tok.muted },
                chip.x,
                chip.x.saturating_add(chip.width),
            );
        }
        let chips_h = raster::palette_filter_chips_height(&layout.filter_chips, cell_h);
        let show_hint = chips_h <= cell_h
            && layout.filter_chips.last().is_none_or(|chip| {
                chip.x.saturating_add(chip.width).saturating_add(chip_gap) <= hint_x
            });
        if show_hint {
            draw_text(
                buffer,
                width,
                Rect::new(hint_x, row_y, hint_w, cell_h),
                Face::Mono,
                small_px,
                hint,
                tok.muted,
                hint_x,
                text_right,
            );
        }
        row_y = row_y.saturating_add(chips_h).saturating_add(blank);
    }

    let list_bottom = layout
        .list_viewport
        .y
        .saturating_add(layout.list_viewport.height);
    let (lines, _) = raster::palette_collect_lines(frame);
    let mut global = lines
        .iter()
        .take(layout.start)
        .filter(|line| matches!(line, PaletteLine::Row(..)))
        .count();
    for (visible, line) in lines
        .iter()
        .skip(layout.start)
        .take(layout.shown)
        .enumerate()
    {
        if !layout.geom.compact && visible > 0 && matches!(line, PaletteLine::Header(_)) {
            row_y = row_y.saturating_add(cell_h);
        }
        if row_y.saturating_add(layout.geom.row_pitch_px) > list_bottom {
            break;
        }
        let row_rect = Rect::new(
            x.saturating_add(chrome.px(6.0)),
            row_y,
            layout.panel_w.saturating_sub(chrome.px(12.0)),
            layout.geom.row_pitch_px,
        );
        let text_y = row_y.saturating_add(layout.geom.row_pitch_px.saturating_sub(cell_h) / 2);
        match *line {
            PaletteLine::Header(section_index) => {
                let section = &frame.sections[section_index];
                let header = if section.subtitle.is_empty() {
                    section.header.to_owned()
                } else {
                    format!("{}  {}", section.header, section.subtitle)
                };
                draw_text(
                    buffer,
                    width,
                    Rect::new(text_x, text_y, text_right.saturating_sub(text_x), cell_h),
                    Face::SemiBold,
                    small_px,
                    &header,
                    tok.muted,
                    text_x,
                    text_right,
                );
                let header_w =
                    graphite::text_width(Face::SemiBold, small_px, &header).ceil() as usize;
                let rule_x = text_x.saturating_add(header_w + chrome.px(10.0));
                if rule_x < text_right {
                    graphite::fill_round_rect(
                        buffer,
                        width,
                        Rect::new(
                            rule_x,
                            text_y.saturating_add(cell_h / 2),
                            text_right - rule_x,
                            1,
                        ),
                        0.0,
                        tok.hairline,
                        255,
                    );
                }
            }
            PaletteLine::Row(section_index, row_index) => {
                let row = &frame.sections[section_index].rows[row_index];
                let selected = global == frame.selected;
                global += 1;
                if selected {
                    graphite::fill_round_rect(buffer, width, row_rect, 6.0, tok.tab_hover, 255);
                    graphite::fill_round_rect(
                        buffer,
                        width,
                        Rect::new(
                            row_rect.x,
                            row_rect.y + 4,
                            chrome.px(2.0).max(2),
                            row_rect.h.saturating_sub(8),
                        ),
                        1.0,
                        accent,
                        255,
                    );
                }
                let gap = chrome.px(14.0);
                let max_pill_h = cell_h.saturating_add(4).min(row_rect.h).max(1);
                let pill_h = layout
                    .geom
                    .row_pitch_px
                    .saturating_sub(chrome.px(6.0))
                    .clamp(18.min(max_pill_h), max_pill_h);
                let control_px = (small_px * 0.92).max(10.0);
                let max_control_w = text_right.saturating_sub(text_x).saturating_sub(
                    natural_name_width
                        .min(text_right.saturating_sub(text_x) / 3)
                        .saturating_add(gap.saturating_mul(2)),
                );
                let (chord_label, chord_px, control_fit) =
                    if let Some(control) = row.control.as_ref().filter(|_| !row.full_width) {
                        let (w, compact) =
                            row_control_width(control, chrome, control_px, pill_h, max_control_w);
                        if w > 0 && w <= max_control_w {
                            ("", w, Some((control, compact)))
                        } else {
                            ("", 0, None)
                        }
                    } else {
                        let chord_label = if row.full_width
                            || raster::palette_chord_fits(
                                text_right.saturating_sub(text_x) / cell_w,
                                graphite::text_width(Face::Mono, small_px, &row.chord_label).ceil()
                                    as usize
                                    / cell_w
                                    + 1,
                                0,
                                raster::PALETTE_MIN_NAME_CELLS,
                                1,
                            ) {
                            row.chord_label.as_str()
                        } else {
                            ""
                        };
                        let chord_px =
                            graphite::text_width(Face::Mono, small_px, chord_label).ceil() as usize;
                        (chord_label, chord_px, None)
                    };
                let chord_x = text_right.saturating_sub(chord_px);
                let available_name_w = chord_x.saturating_sub(text_x.saturating_add(gap));
                let name_w =
                    palette_row_name_width(row.full_width, natural_name_width, available_name_w);
                let name = menu_row_label(&row.name, name_w as f32, px);
                let mut description_x = text_x.saturating_add(name_w).saturating_add(gap);
                let description_right = chord_x.saturating_sub(gap);
                if !row.full_width {
                    let swatch_size = cell_h.saturating_sub(6).clamp(8, 16);
                    let swatch_y = text_y.saturating_add(cell_h.saturating_sub(swatch_size) / 2);
                    let swatch_gap = chrome.px(5.0).max(4);
                    for rgb in row.swatches.into_iter().flatten() {
                        if description_x.saturating_add(swatch_size) > description_right {
                            break;
                        }
                        graphite::fill_round_rect(
                            buffer,
                            width,
                            Rect::new(description_x, swatch_y, swatch_size, swatch_size),
                            3.0,
                            tok.field_line,
                            255,
                        );
                        if swatch_size > 2 {
                            graphite::fill_round_rect(
                                buffer,
                                width,
                                Rect::new(
                                    description_x + 1,
                                    swatch_y + 1,
                                    swatch_size - 2,
                                    swatch_size - 2,
                                ),
                                2.0,
                                rgb,
                                255,
                            );
                        }
                        description_x = description_x
                            .saturating_add(swatch_size)
                            .saturating_add(swatch_gap);
                    }
                }
                let description = if row.full_width {
                    String::new()
                } else {
                    graphite::ellipsize(
                        Face::Regular,
                        small_px,
                        &row.describe,
                        description_right.saturating_sub(description_x) as f32,
                    )
                };
                draw_text(
                    buffer,
                    width,
                    Rect::new(text_x, text_y, name_w, cell_h),
                    Face::Regular,
                    px,
                    &name,
                    if selected { tok.text_strong } else { tok.text },
                    text_x,
                    text_x.saturating_add(name_w),
                );
                draw_text(
                    buffer,
                    width,
                    Rect::new(
                        description_x,
                        text_y,
                        description_right.saturating_sub(description_x),
                        cell_h,
                    ),
                    Face::Regular,
                    small_px,
                    &description,
                    if selected { tok.text } else { tok.muted },
                    description_x,
                    description_right,
                );
                if let Some((control, compact)) = control_fit {
                    let pill_y = row_rect
                        .y
                        .saturating_add(row_rect.h.saturating_sub(pill_h) / 2);
                    paint_row_control(
                        buffer,
                        width,
                        Rect::new(chord_x, pill_y, chord_px, pill_h),
                        control,
                        compact,
                        selected,
                        chrome,
                        control_px,
                        accent,
                        tok,
                    );
                } else {
                    draw_text(
                        buffer,
                        width,
                        Rect::new(chord_x, text_y, chord_px, cell_h),
                        Face::Mono,
                        small_px,
                        chord_label,
                        tok.key_text,
                        chord_x,
                        text_right,
                    );
                }
            }
            PaletteLine::Info(section_index, row_index) => {
                let row = &frame.sections[section_index].rows[row_index];
                let line_index = layout.start + visible;
                // A detail with no label continues the description above it
                // and sits outside the details block.
                let is_detail = |line: Option<&PaletteLine>| {
                    matches!(line, Some(PaletteLine::Info(s, r))
                        if frame.sections[*s].rows[*r].kind == RowKind::Detail
                            && !frame.sections[*s].rows[*r].name.is_empty())
                };
                if is_detail(lines.get(line_index))
                    && !is_detail(line_index.checked_sub(1).and_then(|i| lines.get(i)))
                {
                    // One details block behind each run of detail lines.
                    let run = lines[line_index..]
                        .iter()
                        .take(layout.start + layout.shown - line_index)
                        .take_while(|line| is_detail(Some(line)))
                        .count();
                    let block = Rect::new(
                        row_rect.x,
                        row_rect.y,
                        row_rect.w,
                        layout.geom.row_pitch_px.saturating_mul(run),
                    );
                    // The field fill reads as a well on dark panels; light
                    // panels share the field's white, so tint the block.
                    let fill = if tok.field == tok.panel {
                        raster::mix_rgb(tok.panel, tok.muted, 22)
                    } else {
                        tok.field
                    };
                    graphite::fill_round_rect(buffer, width, block, 6.0, fill, 255);
                }
                paint_info_row(
                    buffer,
                    width,
                    tok,
                    chrome,
                    row,
                    InfoGeom {
                        text_x,
                        text_y,
                        text_right,
                        cell_h,
                        name_w: natural_name_width,
                        px,
                        small_px,
                    },
                );
            }
        }
        row_y = row_y.saturating_add(layout.geom.row_pitch_px);
    }

    if layout.more_line && row_y.saturating_add(cell_h) <= list_bottom {
        let below = lines.len().saturating_sub(layout.start + layout.shown);
        let label = if below > 0 {
            format!("↓ {below} more")
        } else {
            format!("↑ {} more", layout.start)
        };
        draw_text(
            buffer,
            width,
            Rect::new(text_x, row_y, text_right.saturating_sub(text_x), cell_h),
            Face::Regular,
            small_px,
            &label,
            tok.muted,
            text_x,
            text_right,
        );
        row_y = row_y.saturating_add(layout.geom.row_pitch_px);
    }
    if let Some(sb) = layout.scrollbar {
        graphite::fill_round_rect(
            buffer,
            width,
            Rect::new(sb.thumb.x, sb.track.y, sb.thumb.width, sb.track.height),
            sb.thumb.width as f32 / 2.0,
            tok.hairline,
            180,
        );
        graphite::fill_round_rect(
            buffer,
            width,
            Rect::new(sb.thumb.x, sb.thumb.y, sb.thumb.width, sb.thumb.height),
            sb.thumb.width as f32 / 2.0,
            tok.muted,
            235,
        );
    }

    let detail_y = layout
        .detail_y
        .or_else(|| frame.detail.map(|_| row_y.saturating_add(cell_h)))
        .filter(|_| !layout.detail_hidden);
    if let (Some(detail_y), Some(detail)) = (detail_y, frame.detail) {
        let detail_rect = Rect::new(
            x.saturating_add(inset / 2),
            detail_y,
            layout.panel_w.saturating_sub(inset),
            cell_h.saturating_mul(3),
        );
        if let Some(preview) = detail.preview.as_ref() {
            let gap_y = chrome.px(6.0);
            let avail_h = detail_y.saturating_sub(row_y);
            let full_h = cell_h.saturating_mul(3).saturating_add(chrome.px(6.0));
            let compact_h = cell_h.saturating_add(chrome.px(8.0));
            let preview_h = if avail_h >= full_h.saturating_add(gap_y) {
                Some(full_h)
            } else if matches!(preview, PalettePreview::ColorSwatches { .. })
                && avail_h >= compact_h.saturating_add(gap_y)
            {
                Some(compact_h)
            } else {
                None
            };
            if let Some(preview_h) = preview_h {
                let preview_rect = Rect::new(
                    detail_rect.x,
                    detail_y.saturating_sub(preview_h.saturating_add(gap_y)),
                    detail_rect.w,
                    preview_h,
                );
                paint_detail_preview(
                    buffer,
                    width,
                    preview_rect,
                    preview,
                    chrome,
                    px,
                    small_px,
                    cell_h,
                    tok,
                );
            }
        }
        graphite::fill_round_rect(buffer, width, detail_rect, 6.0, tok.field, 255);
        graphite::fill_round_rect(
            buffer,
            width,
            Rect::new(detail_rect.x, detail_rect.y, detail_rect.w, 1),
            0.0,
            tok.field_line,
            255,
        );
        let body_max_w = detail_rect.w.saturating_sub(chrome.px(20.0)) as f32;
        let body = if detail.text.is_empty() {
            detail.name.clone()
        } else {
            format!("{} — {}", detail.name, detail.text)
        };
        let body_lines = wrap_graphite_lines(Face::Regular, small_px, &body, body_max_w, 2);
        for (index, line) in body_lines.iter().enumerate() {
            draw_text(
                buffer,
                width,
                Rect::new(
                    detail_rect.x + chrome.px(10.0),
                    detail_rect.y + cell_h.saturating_mul(index) + 1,
                    detail_rect.w,
                    cell_h,
                ),
                Face::Regular,
                small_px,
                line,
                tok.text,
                detail_rect.x,
                detail_rect.right(),
            );
        }
        let meta = match detail.meta_line.as_deref() {
            Some(line) => line.to_owned(),
            None if detail.chords.is_empty() && detail.config_key.is_empty() => String::new(),
            None if detail.chords.is_empty() => detail.config_key.clone(),
            None if detail.config_key.is_empty() => detail.chords.clone(),
            None => format!("{} · {}", detail.chords, detail.config_key),
        };
        if !meta.is_empty() {
            let meta_line_index = if body_lines.len() >= 2 { 2 } else { 1 };
            let meta_text = graphite::ellipsize(Face::Mono, small_px, &meta, body_max_w);
            draw_text(
                buffer,
                width,
                Rect::new(
                    detail_rect.x + chrome.px(10.0),
                    detail_rect.y + cell_h.saturating_mul(meta_line_index) + 1,
                    detail_rect.w,
                    cell_h,
                ),
                Face::Mono,
                small_px,
                &meta_text,
                tok.muted,
                detail_rect.x,
                detail_rect.right(),
            );
        }
    }

    let footer_y = bottom.saturating_sub(cell_h.saturating_mul(3) / 2);
    draw_text(
        buffer,
        width,
        Rect::new(text_x, footer_y, text_right.saturating_sub(text_x), cell_h),
        Face::Regular,
        small_px,
        &graphite::ellipsize(
            Face::Regular,
            small_px,
            frame.footer,
            text_right.saturating_sub(text_x) as f32,
        ),
        tok.muted,
        text_x,
        text_right,
    );
    Some(layout)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ThemePickerHit {
    Close,
    Row(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ThemePickerLayout {
    pub panel: Rect,
    pub close: Rect,
    pub list: Rect,
    pub footer_y: usize,
    pub row_h: usize,
    pub visible_rows: usize,
    pub scroll: usize,
}

pub(crate) fn theme_picker_layout(
    chrome: ChromeGeom,
    row_count: usize,
    scroll: usize,
    window_w: usize,
    window_h: usize,
) -> Option<ThemePickerLayout> {
    if window_w < chrome.px(320.0) || window_h < chrome.px(220.0) {
        return None;
    }
    let margin = chrome.px(THEME_PAD);
    let panel_w = chrome
        .px(THEME_DIALOG_W)
        .min(window_w.saturating_sub(margin * 2));
    let panel_h = chrome
        .px(THEME_DIALOG_H)
        .min(window_h.saturating_sub(margin * 2));
    let panel = Rect::new(
        window_w.saturating_sub(panel_w) / 2,
        window_h.saturating_sub(panel_h) / 2,
        panel_w,
        panel_h,
    );
    let pad = chrome.px(THEME_PAD);
    let header_h = chrome.px(THEME_HEADER_H);
    let footer_h = chrome.px(THEME_FOOTER_H);
    let list = Rect::new(
        panel.x.saturating_add(pad),
        panel.y.saturating_add(header_h),
        panel.w.saturating_sub(pad.saturating_mul(2)),
        panel.h.saturating_sub(header_h.saturating_add(footer_h)),
    );
    let row_h = chrome.px(THEME_ROW_H).max(1);
    let visible_rows = list.h / row_h;
    if visible_rows == 0 {
        return None;
    }
    let close_size = chrome.px(24.0).max(16);
    let close = Rect::new(
        panel.right().saturating_sub(pad).saturating_sub(close_size),
        panel
            .y
            .saturating_add((header_h.saturating_sub(close_size)) / 2),
        close_size,
        close_size,
    );
    let max_scroll = row_count.saturating_sub(visible_rows);
    Some(ThemePickerLayout {
        panel,
        close,
        list,
        footer_y: panel.y.saturating_add(panel.h).saturating_sub(footer_h),
        row_h,
        visible_rows,
        scroll: scroll.min(max_scroll),
    })
}

pub(crate) fn theme_picker_visible_rows(
    chrome: ChromeGeom,
    theme_count: usize,
    window_w: usize,
    window_h: usize,
) -> usize {
    if theme_count == 0 {
        return 0;
    }
    theme_picker_layout(chrome, theme_count, 0, window_w, window_h)
        .map_or(0, |layout| layout.visible_rows.min(theme_count).max(1))
}

pub(crate) fn theme_picker_hit(
    chrome: ChromeGeom,
    row_count: usize,
    scroll: usize,
    window_w: usize,
    window_h: usize,
    x: usize,
    y: usize,
) -> Option<ThemePickerHit> {
    let layout = theme_picker_layout(chrome, row_count, scroll, window_w, window_h)?;
    if layout.close.contains(x, y) {
        return Some(ThemePickerHit::Close);
    }
    if !layout.list.contains(x, y) {
        return None;
    }
    let index = layout
        .scroll
        .saturating_add(y.saturating_sub(layout.list.y) / layout.row_h);
    (index < row_count).then_some(ThemePickerHit::Row(index))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn theme_picker(
    chrome: ChromeGeom,
    tok: &graphite::Tokens,
    rows: &[ThemePickerRow<'_>],
    selected: Option<usize>,
    scroll: usize,
    preview: &Theme,
    hint: &str,
    surface: OverlaySurface,
    buffer: &mut [u32],
    width: usize,
    height: usize,
    focus_rgb: [u8; 3],
    hovered_row: Option<usize>,
    hovered_close: bool,
) -> Option<ThemePickerLayout> {
    let layout = theme_picker_layout(chrome, rows.len(), scroll, width, height)?;
    let accent = graphite::accent(tok, focus_rgb);
    let panel = layout.panel;
    draw_panel(buffer, width, panel, tok, surface);
    let pad = chrome.px(THEME_PAD);
    let text_x = panel.x.saturating_add(pad);
    let text_right = panel.right().saturating_sub(pad);
    let title = format!("Theme settings · {}", preview.name);
    draw_text(
        buffer,
        width,
        Rect::new(
            text_x,
            panel.y.saturating_add(chrome.px(7.0)),
            text_right - text_x,
            chrome.px(20.0),
        ),
        Face::SemiBold,
        chrome.px(16.0).max(12) as f32,
        &title,
        tok.text_strong,
        text_x,
        layout.close.x,
    );
    draw_text(
        buffer,
        width,
        Rect::new(
            text_x,
            panel.y.saturating_add(chrome.px(30.0)),
            text_right - text_x,
            chrome.px(18.0),
        ),
        Face::Regular,
        chrome.px(12.0).max(10) as f32,
        hint,
        tok.muted,
        text_x,
        text_right,
    );
    let close_fill = if hovered_close {
        tok.tab_hover
    } else {
        tok.field
    };
    graphite::fill_round_rect(buffer, width, layout.close, 6.0, close_fill, 255);
    draw_text(
        buffer,
        width,
        layout.close,
        Face::Regular,
        chrome.px(16.0).max(12) as f32,
        "×",
        tok.text,
        layout.close.x,
        layout.close.right(),
    );

    for index in (layout.scroll..rows.len()).take(layout.visible_rows) {
        let y = layout.list.y + (index - layout.scroll) * layout.row_h;
        let bounds = Rect::new(layout.list.x, y, layout.list.w, layout.row_h);
        let is_selected = selected == Some(index);
        let hovered = hovered_row == Some(index);
        if is_selected || hovered {
            graphite::fill_round_rect(
                buffer,
                width,
                Rect::new(bounds.x, bounds.y + 2, bounds.w, bounds.h.saturating_sub(4)),
                6.0,
                if is_selected {
                    tok.title_focus
                } else {
                    tok.tab_hover
                },
                255,
            );
        }
        if is_selected {
            graphite::fill_round_rect(
                buffer,
                width,
                Rect::new(
                    bounds.x,
                    bounds.y + 8,
                    chrome.px(2.0).max(2),
                    bounds.h.saturating_sub(16),
                ),
                1.0,
                accent,
                255,
            );
        }
        let row = &rows[index];
        let marker = if is_selected { "›" } else { " " };
        let branch = if row.branch { "  ›" } else { "" };
        let label = format!("{marker} {}{branch}", row.label);
        draw_text(
            buffer,
            width,
            Rect::new(bounds.x + chrome.px(12.0), bounds.y, bounds.w, bounds.h),
            Face::Regular,
            chrome.px(13.0).max(10) as f32,
            &label,
            if is_selected {
                tok.text_strong
            } else {
                tok.text
            },
            bounds.x,
            bounds.right(),
        );
    }
    if rows.len() > layout.visible_rows {
        let track = Rect::new(
            layout.list.right().saturating_sub(chrome.px(6.0)),
            layout.list.y,
            chrome.px(4.0).max(3),
            layout.list.h,
        );
        let thumb_h = (track.h.saturating_mul(layout.visible_rows) / rows.len())
            .clamp(chrome.px(22.0).max(12), track.h);
        let travel = track.h.saturating_sub(thumb_h);
        let max_scroll = rows.len().saturating_sub(layout.visible_rows);
        let thumb_y = track.y + layout.scroll.saturating_mul(travel) / max_scroll.max(1);
        graphite::fill_round_rect(
            buffer,
            width,
            Rect::new(track.x, thumb_y, track.w, thumb_h),
            2.0,
            tok.muted,
            255,
        );
    }

    let footer_line = Rect::new(
        panel.x.saturating_add(pad),
        layout.footer_y,
        panel.w.saturating_sub(pad.saturating_mul(2)),
        1,
    );
    graphite::fill_round_rect(buffer, width, footer_line, 0.0, tok.hairline, 255);
    draw_text(
        buffer,
        width,
        Rect::new(
            text_x,
            layout.footer_y.saturating_add(chrome.px(4.0)),
            chrome.px(80.0),
            chrome.px(16.0),
        ),
        Face::Regular,
        chrome.px(10.5).max(9) as f32,
        "ANSI 0–15",
        tok.muted,
        text_x,
        text_right,
    );
    let swatch_x = text_x.saturating_add(chrome.px(78.0));
    let swatch_y = layout.footer_y.saturating_add(chrome.px(6.0));
    let swatch_w = text_right.saturating_sub(swatch_x) / 16;
    let swatch_h = chrome.px(10.0).max(6);
    for (index, color) in preview.ansi.iter().enumerate() {
        let x = swatch_x.saturating_add(index.saturating_mul(swatch_w));
        if x >= text_right {
            break;
        }
        graphite::fill_round_rect(
            buffer,
            width,
            Rect::new(
                x,
                swatch_y,
                swatch_w.saturating_sub(chrome.px(1.0)).max(1),
                swatch_h,
            ),
            2.0,
            *color,
            255,
        );
    }
    Some(layout)
}

/// Paint small host feedback chips with the opaque Graphite text treatment.
pub(crate) fn toast(
    chrome: ChromeGeom,
    tok: &graphite::Tokens,
    label: &str,
    rect: Rect,
    buffer: &mut [u32],
    stride: usize,
) {
    if rect.w == 0 || rect.h == 0 {
        return;
    }
    crate::modal_scrim::frost_around(
        buffer,
        stride,
        rect.x,
        rect.y,
        rect.w,
        rect.h,
        chrome.px(6.0),
    );
    graphite::fill_round_rect(buffer, stride, rect, 6.0, tok.tab_active, 255);
    graphite::fill_round_rect(
        buffer,
        stride,
        Rect::new(rect.x, rect.y, rect.w, 1),
        0.0,
        tok.hairline,
        255,
    );
    let text = graphite::ellipsize(
        Face::Regular,
        chrome.px(11.0).max(9) as f32,
        label.trim(),
        rect.w.saturating_sub(chrome.px(14.0)) as f32,
    );
    draw_text(
        buffer,
        stride,
        Rect::new(
            rect.x.saturating_add(chrome.px(7.0)),
            rect.y,
            rect.w,
            rect.h,
        ),
        Face::Regular,
        chrome.px(11.0).max(9) as f32,
        &text,
        tok.text,
        rect.x,
        rect.right(),
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn find_prompt(
    chrome: ChromeGeom,
    tok: &graphite::Tokens,
    label: &str,
    rect: Rect,
    buffer: &mut [u32],
    stride: usize,
) {
    if rect.w == 0 || rect.h == 0 {
        return;
    }
    graphite::fill_round_rect(buffer, stride, rect, 5.0, tok.field, 255);
    graphite::fill_round_rect(
        buffer,
        stride,
        Rect::new(rect.x, rect.y, rect.w, 1),
        0.0,
        tok.field_line,
        255,
    );
    let text = graphite::ellipsize(
        Face::Regular,
        chrome.px(11.0).max(9) as f32,
        label.trim(),
        rect.w.saturating_sub(chrome.px(16.0)) as f32,
    );
    draw_text(
        buffer,
        stride,
        Rect::new(
            rect.x.saturating_add(chrome.px(8.0)),
            rect.y,
            rect.w,
            rect.h,
        ),
        Face::Regular,
        chrome.px(11.0).max(9) as f32,
        &text,
        tok.text,
        rect.x,
        rect.right(),
    );
}

/// Paint a plain one-row Graphite notice above the spaces rail.
///
/// Config errors and the edit-config hint use this path. The Ctrl+Shift
/// shortcut overlay is [`legend_keys`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn legend(
    chrome: ChromeGeom,
    tok: &graphite::Tokens,
    text: &str,
    buffer: &mut [u32],
    stride: usize,
    bottom: usize,
    rows: usize,
    alpha: u8,
) {
    if stride == 0 || bottom == 0 || rows == 0 {
        return;
    }
    let row_h = chrome.px(22.0).max(16);
    let h = row_h.saturating_mul(rows).min(bottom);
    let y = bottom.saturating_sub(h);
    raster::fill_rect_argb(buffer, stride, 0, y, stride, h, tok.status_bar, alpha);
    graphite::fill_round_rect(
        buffer,
        stride,
        Rect::new(0, y, stride, 1),
        0.0,
        tok.status_line,
        255,
    );
    let label = graphite::ellipsize(
        Face::Regular,
        chrome.px(11.0).max(9) as f32,
        text,
        stride.saturating_sub(chrome.px(24.0)) as f32,
    );
    draw_text(
        buffer,
        stride,
        Rect::new(chrome.px(12.0), y, stride, h),
        Face::Regular,
        chrome.px(11.0).max(9) as f32,
        &label,
        tok.text,
        0,
        stride,
    );
}

/// Paint the one-row Graphite Ctrl+Shift keycap legend above the spaces rail.
///
/// Chips match the command-field keycap: mono text on `key`, a `key_line`
/// outline, `key_text` ink. Labels stay the compact chord-strip spellings
/// (`C-S-B`, `C-S-[`, `C-S-]`), so the focus-ring `[` and `]` keys are two
/// chips beside the color caption and the bar-background chip is the next
/// group. A group that does not fit is left off the row. The painter does
/// not ellipsize through a chip.
#[allow(clippy::too_many_arguments)]
pub(crate) fn legend_keys(
    chrome: ChromeGeom,
    tok: &graphite::Tokens,
    runs: &[LegendRun],
    buffer: &mut [u32],
    stride: usize,
    bottom: usize,
    rows: usize,
    alpha: u8,
) -> LegendPaint {
    if stride == 0 || bottom == 0 || rows == 0 {
        return LegendPaint::default();
    }
    let row_h = chrome.px(22.0).max(16);
    let bar_h = row_h.saturating_mul(rows).min(bottom);
    let y = bottom.saturating_sub(bar_h);
    raster::fill_rect_argb(buffer, stride, 0, y, stride, bar_h, tok.status_bar, alpha);
    graphite::fill_round_rect(
        buffer,
        stride,
        Rect::new(0, y, stride, 1),
        0.0,
        tok.status_line,
        255,
    );
    let packed = graphite::legend_pack(chrome, runs, stride, bottom, rows);
    let scale = chrome.scale_milli as f32 / 1000.0;
    let key_px = graphite::KEY_TEXT * scale;
    let label_px = chrome.px(11.0).max(9) as f32;
    let pad = (graphite::KEY_PAD_X * scale).round() as usize;
    let radius = 4.0 * scale;
    for item in &packed.texts {
        draw_text(
            buffer,
            stride,
            item.rect,
            Face::Regular,
            label_px,
            &item.text,
            tok.text,
            0,
            stride,
        );
    }
    for chip in &packed.chips {
        let rect = chip.rect;
        graphite::outlined_round_rect(buffer, stride, rect, radius, tok.key_line, tok.key);
        draw_text(
            buffer,
            stride,
            Rect::new(
                rect.x.saturating_add(pad),
                rect.y,
                rect.w.saturating_sub(pad),
                rect.h,
            ),
            Face::Mono,
            key_px,
            &chip.label,
            tok.key_text,
            rect.x,
            rect.right(),
        );
    }
    for caption in &packed.caption_rects {
        draw_text(
            buffer,
            stride,
            caption.rect,
            Face::Regular,
            label_px,
            &caption.text,
            tok.text,
            0,
            stride,
        );
    }
    packed
}

fn splash_ink(ink: [u8; 3], art: bool, tok: &graphite::Tokens, accent: graphite::Rgb) -> [u8; 3] {
    if art {
        return if ink == prismattyc_core::splash::INK {
            tok.text_strong
        } else {
            ink
        };
    }
    match ink {
        crate::splash::DIM => tok.muted,
        crate::splash::ACCENT | prismattyc_core::splash::LINK => accent,
        prismattyc_core::splash::INK => tok.text_strong,
        other => other,
    }
}

/// Height of one splash text line; the fit uses it to count rows.
pub(crate) fn splash_line_height(font: &FontMetrics, chrome: ChromeGeom) -> usize {
    font.cell_h.max(chrome.px(20.0)).max(1)
}

pub(crate) fn splash_text(text: &str) -> &str {
    if text == "⏎" {
        "Enter"
    } else {
        text
    }
}

pub(crate) fn splash_line_style(
    fitted: &crate::splash::Fitted,
    line: usize,
    font: &FontMetrics,
    chrome: ChromeGeom,
) -> (Face, f32) {
    if line < fitted.art_rows {
        (Face::Mono, font.px)
    } else if line == fitted.title_line {
        (Face::SemiBold, chrome.px(16.0).max(12) as f32)
    } else {
        (Face::Regular, chrome.px(13.0).max(10) as f32)
    }
}

/// Paint the launch splash with Graphite ground, copy and chrome typography.
/// The established monospace art painter keeps its flare placement and
/// animation, while Graphite tokens make the fill readable in both variants.
#[allow(clippy::too_many_arguments)]
pub(crate) fn splash(
    font: &FontMetrics,
    chrome: ChromeGeom,
    tok: &graphite::Tokens,
    fitted: &crate::splash::Fitted,
    animation_ms: Option<u64>,
    surface: OverlaySurface,
    buffer: &mut [u32],
    stride: usize,
    height: usize,
    focus_rgb: [u8; 3],
) {
    let lines = &fitted.lines;
    if stride == 0 || height == 0 || font.cell_h == 0 {
        return;
    }
    let accent = graphite::accent(tok, focus_rgb);
    raster::paint_overlay_surface_rounded(
        buffer, stride, 0, 0, stride, height, 0.0, tok.ground, surface,
    );

    let art_rows = fitted.art_rows;
    let animation_ms = animation_ms.filter(|_| fitted.animated_art());
    let line_widths: Vec<usize> = lines
        .iter()
        .enumerate()
        .map(|(index, line)| {
            let (face, px) = splash_line_style(fitted, index, font, chrome);
            line.iter()
                .map(|(text, _)| graphite::text_width(face, px, splash_text(text)))
                .sum::<f32>()
                .ceil() as usize
        })
        .collect();
    let block_w = line_widths.iter().copied().max().unwrap_or(0).min(stride);
    let line_h = splash_line_height(font, chrome);
    let block_h = line_h.saturating_mul(lines.len()).min(height);
    let x0 = stride.saturating_sub(block_w) / 2;
    let y0 = height.saturating_sub(block_h) / 2;

    for (index, line) in lines.iter().enumerate() {
        if index < art_rows {
            continue;
        }
        let row_y = y0.saturating_add(index.saturating_mul(line_h));
        if row_y >= height {
            break;
        }
        let (face, px) = splash_line_style(fitted, index, font, chrome);
        let center_y = row_y as f32 + line_h as f32 / 2.0;
        let mut pen = x0 as f32;
        for (text, ink) in line {
            let text = splash_text(text);
            pen = graphite::draw_text(
                buffer,
                stride,
                pen,
                center_y,
                face,
                px,
                text,
                splash_ink(*ink, index < art_rows, tok, accent),
                x0,
                stride,
            );
        }
    }
    if art_rows > 0 {
        let art_lines: Vec<Vec<crate::splash::Span>> = lines
            .iter()
            .enumerate()
            .map(|(index, line)| {
                line.iter()
                    .map(|(text, ink)| {
                        (
                            text.clone(),
                            splash_ink(*ink, index < art_rows, tok, accent),
                        )
                    })
                    .collect()
            })
            .collect();
        raster::rasterize_splash_art(
            font,
            &art_lines,
            buffer,
            stride,
            height,
            animation_ms,
            art_rows,
        );
    }
}

/// Paint the walkthrough caption using the same rounded Graphite surface and
/// tokens as the dialogs while retaining the classic caption's hit geometry.
#[allow(clippy::too_many_arguments)]
pub(crate) fn walkthrough_caption(
    font: &FontMetrics,
    chrome: ChromeGeom,
    tok: &graphite::Tokens,
    view: &crate::walkthrough::CaptionView,
    band: crate::walkthrough::CaptionBand,
    surface: OverlaySurface,
    buffer: &mut [u32],
    stride: usize,
    focus_rgb: [u8; 3],
    hovered: Option<crate::walkthrough::CaptionHit>,
) {
    if band.w == 0 || band.h == 0 || font.cell_w == 0 || font.cell_h == 0 {
        return;
    }

    let caption_opacity = f32::from(crate::walkthrough::CAPTION_ALPHA) / 255.0;
    draw_panel(
        buffer,
        stride,
        Rect::new(band.x, band.y, band.w, band.h),
        tok,
        OverlaySurface {
            opacity: surface.opacity * caption_opacity,
            blur_radius: surface.blur_radius,
        },
    );
    let accent = graphite::accent(tok, focus_rgb);
    let px = chrome.px(12.0).max(10) as f32;
    let small_px = chrome.px(10.5).max(9) as f32;
    let pad_x = font.cell_w;
    let pad_y = font.cell_h / 4 + 1;
    let line1_y = band.y.saturating_add(pad_y);
    let line2_y = line1_y.saturating_add(font.cell_h);
    let line1_x = band.x.saturating_add(pad_x);
    let line1_right = band.dismiss.x.saturating_sub(chrome.px(8.0));
    if line1_right > line1_x {
        let caption = graphite::ellipsize(
            Face::SemiBold,
            px,
            &view.caption,
            line1_right.saturating_sub(line1_x) as f32,
        );
        draw_text(
            buffer,
            stride,
            Rect::new(line1_x, line1_y, line1_right - line1_x, font.cell_h),
            Face::SemiBold,
            px,
            &caption,
            tok.text_strong,
            line1_x,
            line1_right,
        );
    }

    paint_caption_button(
        buffer,
        stride,
        tok,
        band.dismiss,
        "×",
        crate::walkthrough::CaptionHit::Dismiss,
        hovered,
        accent,
        small_px,
    );

    let line2_right = band
        .show_me
        .or(band.skip)
        .map(|rect| rect.x.saturating_sub(font.cell_w / 2))
        .unwrap_or(band.x.saturating_add(band.w).saturating_sub(pad_x));
    if line2_right > line1_x {
        let line2 = graphite::ellipsize(
            Face::Regular,
            small_px,
            &view.line2,
            line2_right.saturating_sub(line1_x) as f32,
        );
        draw_text(
            buffer,
            stride,
            Rect::new(line1_x, line2_y, line2_right - line1_x, font.cell_h),
            Face::Regular,
            small_px,
            &line2,
            tok.muted,
            line1_x,
            line2_right,
        );
    }
    if let Some(rect) = band.show_me {
        paint_caption_button(
            buffer,
            stride,
            tok,
            rect,
            crate::walkthrough::SHOW_ME_LABEL,
            crate::walkthrough::CaptionHit::ShowMe,
            hovered,
            accent,
            small_px,
        );
    }
    if let Some(rect) = band.skip {
        paint_caption_button(
            buffer,
            stride,
            tok,
            rect,
            crate::walkthrough::SKIP_LABEL,
            crate::walkthrough::CaptionHit::Skip,
            hovered,
            accent,
            small_px,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_caption_button(
    buffer: &mut [u32],
    stride: usize,
    tok: &graphite::Tokens,
    rect: crate::walkthrough::CaptionRect,
    label: &str,
    target: crate::walkthrough::CaptionHit,
    hovered: Option<crate::walkthrough::CaptionHit>,
    accent: graphite::Rgb,
    px: f32,
) {
    let rect = Rect::new(rect.x, rect.y, rect.w, rect.h);
    if hovered == Some(target) {
        graphite::fill_round_rect(buffer, stride, rect, 4.0, tok.tab_hover, 255);
    }
    let color = if target == crate::walkthrough::CaptionHit::Dismiss {
        tok.muted
    } else {
        accent
    };
    let label = graphite::ellipsize(Face::Regular, px, label, rect.w as f32);
    draw_text(
        buffer,
        stride,
        rect,
        Face::Regular,
        px,
        &label,
        color,
        rect.x,
        rect.right(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::palette::PaletteRow;
    use crate::raster::{pack_argb, PaletteLayoutMode, PalettePointerTarget};
    use crate::theme::ThemeVariant;

    fn graphite_chrome() -> ChromeGeom {
        ChromeGeom {
            graphite: true,
            scale_milli: 1_000,
        }
    }

    fn write_palette_png(path: &std::path::Path, pixels: &[u32], width: usize, height: usize) {
        let file = std::fs::File::create(path).expect("create palette screenshot");
        let mut encoder = png::Encoder::new(file, width as u32, height as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("write palette PNG header");
        let rgba = pixels
            .iter()
            .flat_map(|pixel| {
                [
                    ((pixel >> 16) & 0xff) as u8,
                    ((pixel >> 8) & 0xff) as u8,
                    (pixel & 0xff) as u8,
                    ((pixel >> 24) & 0xff) as u8,
                ]
            })
            .collect::<Vec<_>>();
        writer
            .write_image_data(&rgba)
            .expect("write palette PNG pixels");
    }

    #[test]
    fn all_graphite_menu_surfaces_render_long_rows_without_ellipses() {
        let Ok(font) = FontMetrics::load(14.0) else {
            return;
        };
        let chrome = graphite_chrome();
        let screenshot_dir = std::env::var_os("PT67_SCREENSHOT_DIR").map(std::path::PathBuf::from);
        if let Some(dir) = &screenshot_dir {
            std::fs::create_dir_all(dir).expect("create screenshot directory");
        }
        for (name, header, label) in [
            (
                "command-palette",
                "MATCHES",
                "Installed pmux: Prismattyc host package 0.3.48",
            ),
            (
                "pane-context",
                "PANE ACTIONS",
                "Running host: Prismattyc app version 0.3.48",
            ),
            (
                "space-picker",
                "OPEN SPACE",
                "Installed pmuxd: Prismattyc session daemon 0.3.48",
            ),
            (
                "update-result",
                "UPDATE AND RESTART RESULT",
                "Running daemon: Prismattyc session daemon 0.3.48",
            ),
            (
                "settings-popup",
                "SPACES SETTINGS",
                "Running host: Prismattyc desktop application version 0.3.48",
            ),
            (
                "theme-picker",
                "THEME",
                "Installed pmux: Prismattyc host package 0.3.48",
            ),
            (
                "save-space",
                "NEW SPACE",
                "Installed pmuxd: Prismattyc session daemon 0.3.48",
            ),
            (
                "restore-prompt",
                "RESTORE",
                "Running daemon: Prismattyc session daemon 0.3.48",
            ),
            (
                "space-context",
                "SPACE ACTIONS",
                "Running host: Prismattyc desktop application version 0.3.48",
            ),
        ] {
            let width = 1600;
            let height = 1000;
            let render = |row_name: &str| {
                let mut row = PaletteRow::plain(row_name.into(), String::new(), String::new());
                row.full_width = true;
                let rows = [row];
                let sections = [crate::raster::PaletteSection {
                    header,
                    subtitle: "",
                    rows: &rows,
                }];
                let frame = PaletteFrame {
                    layout_mode: PaletteLayoutMode::ContentFit,
                    query: None,
                    query_focused: false,
                    chips: None,
                    sections: &sections,
                    selected: 0,
                    scroll: 0,
                    detail: None,
                    footer: "Enter choose · Esc close",
                };
                let mut buffer = vec![pack_argb(255, [40, 40, 40]); width * height];
                let layout = palette(
                    &font,
                    &graphite::DARK,
                    chrome,
                    [98, 168, 255],
                    &frame,
                    OverlaySurface::default(),
                    &mut buffer,
                    width,
                    height,
                    None,
                    None,
                )
                .expect("normal-width menu renders");
                assert!(buffer
                    .iter()
                    .any(|pixel| *pixel != pack_argb(255, [40, 40, 40])));
                (buffer, layout)
            };
            let before_label = graphite::ellipsize(Face::Regular, 13.0, label, 190.0);
            assert!(
                before_label.contains('…'),
                "{name} must reproduce the legacy cap"
            );
            let (before, _) = render(&before_label);
            let (after, layout) = render(label);
            assert_eq!(
                menu_row_label(label, layout.panel_w as f32, chrome.px(13.0) as f32),
                label
            );
            if let Some(dir) = &screenshot_dir {
                write_palette_png(
                    &dir.join(format!("{name}-before.png")),
                    &before,
                    width,
                    height,
                );
                write_palette_png(
                    &dir.join(format!("{name}-after.png")),
                    &after,
                    width,
                    height,
                );
            }
        }
        assert_eq!(palette_row_name_width(true, 190, 600), 600);
        assert_eq!(palette_row_name_width(false, 240, 600), 240);
        assert!(menu_row_label("Installed pmux: pmux 0.3.48", 150.0, 13.0).ends_with("0.3.48"));
        assert!(
            menu_row_label("Installed pmux: pmux 0.3.48-rc.1", 165.0, 13.0)
                .ends_with("0.3.48-rc.1")
        );
    }

    #[test]
    fn palette_fixed_size_keeps_one_panel_and_filter_hits_align() {
        let Ok(font) = FontMetrics::load(14.0) else {
            return;
        };
        let chrome = graphite_chrome();
        let small = vec![PaletteRow::plain(
            "Open space".into(),
            "Open a saved space".into(),
            "⌘O".into(),
        )];
        let many: Vec<_> = (0..80)
            .map(|index| {
                PaletteRow::plain(
                    format!("Command {index} {}", "w".repeat(180)),
                    "A command description that is much longer than the column".into(),
                    "⌘K".into(),
                )
            })
            .collect();
        let labels = ["All", "Spaces", "Windows"];
        let small_sections = [crate::raster::PaletteSection {
            header: "MATCHES",
            subtitle: "open",
            rows: &small,
        }];
        let many_sections = [crate::raster::PaletteSection {
            header: "MATCHES",
            subtitle: "open",
            rows: &many,
        }];
        let small_frame = PaletteFrame {
            layout_mode: PaletteLayoutMode::FixedSize,
            query: Some("open"),
            query_focused: true,
            chips: Some((&labels, 0)),
            sections: &small_sections,
            selected: 0,
            scroll: 0,
            detail: None,
            footer: "Enter run · Esc close",
        };
        let many_frame = PaletteFrame {
            sections: &many_sections,
            ..small_frame
        };
        let mut buffer = vec![pack_argb(255, [40, 40, 40]); 1280 * 800];
        let small_layout = palette(
            &font,
            &graphite::DARK,
            chrome,
            [98, 168, 255],
            &small_frame,
            OverlaySurface::default(),
            &mut buffer,
            1280,
            800,
            Some(1),
            None,
        )
        .expect("small palette fits");
        let many_layout = palette(
            &font,
            &graphite::DARK,
            chrome,
            [98, 168, 255],
            &many_frame,
            OverlaySurface::default(),
            &mut buffer,
            1280,
            800,
            Some(1),
            None,
        )
        .expect("large palette fits");
        assert_eq!(
            (
                small_layout.panel_x,
                small_layout.panel_y,
                small_layout.panel_w,
                small_layout.panel_h
            ),
            (
                many_layout.panel_x,
                many_layout.panel_y,
                many_layout.panel_w,
                many_layout.panel_h
            ),
            "a longer command must not resize the card"
        );
        let grown = PaletteFrame {
            layout_mode: PaletteLayoutMode::FixedHeight,
            ..many_frame
        };
        let grown_layout = palette(
            &font,
            &graphite::DARK,
            chrome,
            [98, 168, 255],
            &grown,
            OverlaySurface::default(),
            &mut buffer,
            1280,
            800,
            None,
            None,
        )
        .expect("content-width palette fits");
        assert!(
            grown_layout.panel_w > many_layout.panel_w,
            "following the longest name still widens the old layout"
        );
        let chip = many_layout.filter_chips[1];
        assert_eq!(
            raster::palette_pointer_hit(
                &many_layout,
                chip.x + chip.width / 2,
                chip.y + chip.height / 2,
            ),
            Some(PalettePointerTarget::Filter(1))
        );
        let row = many_layout.rows[0];
        assert_eq!(
            raster::palette_pointer_hit(
                &many_layout,
                many_layout.panel_x + 8,
                row.y + many_layout.geom.row_pitch_px / 2,
            ),
            Some(PalettePointerTarget::Row(0))
        );
    }

    #[test]
    fn palette_anchor_sits_under_the_dropdown_and_keeps_row_hits() {
        let Ok(font) = FontMetrics::load(14.0) else {
            return;
        };
        let chrome = graphite_chrome();
        let rows = vec![PaletteRow::plain(
            "demo".into(),
            "2 sessions".into(),
            String::new(),
        )];
        let sections = [crate::raster::PaletteSection {
            header: "OPEN SPACE",
            subtitle: "",
            rows: &rows,
        }];
        let frame = PaletteFrame {
            layout_mode: PaletteLayoutMode::FixedSize,
            query: Some(""),
            query_focused: true,
            chips: None,
            sections: &sections,
            selected: 0,
            scroll: 0,
            detail: None,
            footer: "Enter open · Esc close",
        };
        let mut buffer = vec![pack_argb(255, [24, 27, 33]); 1280 * 800];
        let centered = palette(
            &font,
            &graphite::DARK,
            chrome,
            [98, 168, 255],
            &frame,
            OverlaySurface::default(),
            &mut buffer,
            1280,
            800,
            None,
            None,
        )
        .expect("centered palette");
        let anchored = palette(
            &font,
            &graphite::DARK,
            chrome,
            [98, 168, 255],
            &frame,
            OverlaySurface::default(),
            &mut buffer,
            1280,
            800,
            None,
            Some((36, 52)),
        )
        .expect("anchored palette");
        assert_eq!(
            (anchored.panel_w, anchored.panel_h),
            (centered.panel_w, centered.panel_h)
        );
        assert_eq!(anchored.panel_x, 36);
        assert_eq!(anchored.panel_y, 52);
        let row = anchored.rows[0];
        let centered_row = centered.rows[0];
        assert_eq!(
            row.y as isize - centered_row.y as isize,
            anchored.panel_y as isize - centered.panel_y as isize
        );
        assert_eq!(
            raster::palette_pointer_hit(
                &anchored,
                anchored.panel_x + 8,
                row.y + anchored.geom.row_pitch_px / 2,
            ),
            Some(PalettePointerTarget::Row(0))
        );
    }

    #[test]
    fn menu_cards_keep_one_inset_chrome_in_both_themes() {
        use crate::modal_scrim::{self, Look};
        use crate::raster::{PaletteFrame, PaletteSection};
        let Ok(font) = FontMetrics::load(14.0) else {
            return;
        };
        let chrome = graphite_chrome();
        let cols = 140;
        let window_rows = 48;
        let width = cols * font.cell_w;
        let height = window_rows * font.cell_h;
        let shots = std::env::var_os("MENU_CHROME_SHOTS").map(std::path::PathBuf::from);
        if let Some(dir) = &shots {
            std::fs::create_dir_all(dir).expect("screenshot directory");
        }
        let light = crate::theme::builtins()
            .iter()
            .find(|theme| theme.variant == ThemeVariant::Light)
            .expect("a light theme")
            .clone();
        let plugin = format!("org.example.{}", "plug-in-".repeat(8));
        let surfaces = [
            ("palette", "MATCHES", PaletteLayoutMode::FixedSize, false),
            (
                "plugins",
                "SETTINGS — Plug-ins",
                PaletteLayoutMode::FixedPanel {
                    widest_label: crate::settings::Panel::widest_label(),
                },
                false,
            ),
            (
                "restore",
                "Restore workspace",
                PaletteLayoutMode::ContentFit,
                true,
            ),
            (
                "update",
                "UPDATE AND RESTART",
                PaletteLayoutMode::ContentFit,
                true,
            ),
            ("context", "PANE", PaletteLayoutMode::ContentFit, true),
        ];
        let mut fixed_rect: Option<(usize, usize, usize, usize)> = None;
        for variant in [ThemeVariant::Dark, ThemeVariant::Light] {
            let tok = graphite::tokens(variant);
            let classic = if variant == ThemeVariant::Dark {
                crate::theme::default_theme().clone()
            } else {
                light.clone()
            };
            let mut shared: Option<(usize, usize, usize, usize)> = None;
            for (name, header, mode, content) in surfaces {
                let rows = match name {
                    "palette" => vec![PaletteRow::plain(
                        "Split right".into(),
                        "Split the focused pane".into(),
                        "⌘\\".into(),
                    )],
                    "plugins" => vec![
                        PaletteRow::plain(
                            "Plug-ins".into(),
                            "No network, or the catalog fetch failed".into(),
                            String::new(),
                        ),
                        PaletteRow::plain(
                            plugin.clone(),
                            "Stale · 1.2.0 installed · Enabled".into(),
                            String::new(),
                        ),
                    ],
                    "restore" => vec![
                        PaletteRow::plain(
                            "Restore workspace".into(),
                            "Reconnect saved sessions".into(),
                            "R".into(),
                        ),
                        PaletteRow::plain(
                            "Start fresh".into(),
                            "Keep this fresh window".into(),
                            "Esc".into(),
                        ),
                    ],
                    "update" => vec![
                        PaletteRow::plain(
                            "Check for updates".into(),
                            "Compare installed and available versions".into(),
                            String::new(),
                        ),
                        PaletteRow::plain(
                            "Update and restart all components".into(),
                            "Review running sessions".into(),
                            String::new(),
                        ),
                    ],
                    _ => vec![
                        PaletteRow::plain("Split right".into(), "Add a pane".into(), String::new()),
                        PaletteRow::plain(
                            "Close pane".into(),
                            "Close the focused pane".into(),
                            String::new(),
                        ),
                    ],
                };
                let sections = [PaletteSection {
                    header,
                    subtitle: "",
                    rows: &rows,
                }];
                let frame = PaletteFrame {
                    layout_mode: mode,
                    query: (name == "palette").then_some(""),
                    query_focused: name == "palette",
                    chips: None,
                    sections: &sections,
                    selected: 0,
                    scroll: 0,
                    detail: None,
                    footer: "Enter select · Esc close",
                };
                let mut buffer = vec![pack_argb(255, tok.ground); width * height];
                modal_scrim::paint(&mut buffer, width, height, Look::new(variant, 1.0), 1.0);
                let backdrop = buffer[0];
                let layout = palette(
                    &font,
                    tok,
                    chrome,
                    [98, 168, 255],
                    &frame,
                    OverlaySurface::default(),
                    &mut buffer,
                    width,
                    height,
                    None,
                    None,
                )
                .unwrap_or_else(|| panic!("{name} paints"));
                let rect = (
                    layout.panel_x,
                    layout.panel_y,
                    layout.panel_w,
                    layout.panel_h,
                );
                assert!(
                    rect.0 > font.cell_w
                        && rect.1 > font.cell_h / 2
                        && rect.0 + rect.2 + font.cell_w < width
                        && rect.1 + rect.3 + font.cell_h < height,
                    "{name} {variant:?} fills the window: {rect:?} in {width}x{height}"
                );
                assert_eq!(
                    buffer[rect.1 * width + rect.0],
                    backdrop,
                    "{name} {variant:?} corner is not the frosted backdrop"
                );
                let interior = buffer[(rect.1 + rect.3 / 2) * width + rect.0 + rect.2 / 2];
                assert_ne!(interior, backdrop, "{name} {variant:?} card is invisible");
                if content {
                    let fixed = fixed_rect.expect("fixed card measured first");
                    assert!(
                        rect.3 < fixed.3,
                        "{name} should size to its rows, not the {}px card",
                        fixed.3
                    );
                } else if let Some(previous) = shared {
                    assert_eq!(rect, previous, "{name} {variant:?} moved the card");
                } else {
                    shared = Some(rect);
                    if variant == ThemeVariant::Dark {
                        fixed_rect = Some(rect);
                    }
                }
                let mut classic_buffer = vec![pack_argb(255, classic.default_bg); width * height];
                let classic_layout = crate::raster::rasterize_palette(
                    &font,
                    &frame,
                    &classic,
                    OverlaySurface::default(),
                    &mut classic_buffer,
                    width,
                    height,
                    [98, 168, 255],
                )
                .expect("classic card");
                assert_eq!(
                    (
                        classic_layout.panel_x,
                        classic_layout.panel_y,
                        classic_layout.panel_w,
                        classic_layout.panel_h
                    ),
                    rect,
                    "{name} classic card diverges"
                );
                if let Some(dir) = &shots {
                    let tag = if variant == ThemeVariant::Dark {
                        "dark"
                    } else {
                        "light"
                    };
                    write_palette_png(
                        &dir.join(format!("after-{name}-{tag}.png")),
                        &buffer,
                        width,
                        height,
                    );
                }
            }
        }

        // The previous layout let the longest row widen the card.
        if let Some(dir) = &shots {
            for (name, label) in [("before-short", "Open"), ("before-long", plugin.as_str())] {
                let rows = [PaletteRow::plain(
                    label.into(),
                    "A description beside the label".into(),
                    "⌘K".into(),
                )];
                let sections = [PaletteSection {
                    header: "MATCHES",
                    subtitle: "",
                    rows: &rows,
                }];
                let frame = PaletteFrame {
                    layout_mode: PaletteLayoutMode::FixedHeight,
                    query: Some(""),
                    query_focused: true,
                    chips: None,
                    sections: &sections,
                    selected: 0,
                    scroll: 0,
                    detail: None,
                    footer: "Enter run · Esc close",
                };
                let mut buffer = vec![pack_argb(255, graphite::DARK.ground); width * height];
                modal_scrim::paint(
                    &mut buffer,
                    width,
                    height,
                    Look::new(ThemeVariant::Dark, 1.0),
                    1.0,
                );
                palette(
                    &font,
                    &graphite::DARK,
                    chrome,
                    [98, 168, 255],
                    &frame,
                    OverlaySurface::default(),
                    &mut buffer,
                    width,
                    height,
                    None,
                    None,
                )
                .expect("before card");
                write_palette_png(&dir.join(format!("{name}.png")), &buffer, width, height);
            }
        }
    }

    fn issue_space_rows(count: usize) -> Vec<PaletteRow> {
        (0..count)
            .map(|index| {
                let name = match index {
                    0 => "cairn".to_string(),
                    1 => "scorecard".to_string(),
                    2 => "rookrunner".to_string(),
                    3 => "Prismattyc".to_string(),
                    4 => "Codemap".to_string(),
                    5 => "Dogfood".to_string(),
                    _ => format!("space-{index}"),
                };
                PaletteRow::plain(name, "2 sessions".into(), String::new())
            })
            .collect()
    }

    #[test]
    fn graphite_space_menu_click_opens_and_outside_click_closes() {
        let Ok(font) = FontMetrics::load(14.0) else {
            return;
        };
        let chrome = graphite_chrome();
        let rows = issue_space_rows(24);
        let sections = [crate::raster::PaletteSection {
            header: "OPEN SPACE",
            subtitle: "",
            rows: &rows,
        }];
        let frame = PaletteFrame {
            layout_mode: PaletteLayoutMode::FixedSize,
            query: Some(""),
            query_focused: true,
            chips: None,
            sections: &sections,
            selected: 1,
            scroll: 0,
            detail: None,
            footer: "Click or Enter open · Esc close",
        };
        let width = 1280;
        let height = 800;
        let mut opaque = vec![pack_argb(255, [16, 18, 22]); width * height];
        let anchored = palette(
            &font,
            &graphite::DARK,
            chrome,
            [98, 168, 255],
            &frame,
            OverlaySurface::default(),
            &mut opaque,
            width,
            height,
            None,
            Some((36, 52)),
        )
        .expect("anchored space menu");
        let mut centered_buf = opaque.clone();
        let centered = palette(
            &font,
            &graphite::DARK,
            chrome,
            [98, 168, 255],
            &frame,
            OverlaySurface::default(),
            &mut centered_buf,
            width,
            height,
            None,
            None,
        )
        .expect("centered space menu");
        assert_eq!(
            (anchored.panel_w, anchored.panel_h),
            (centered.panel_w, centered.panel_h)
        );
        assert_eq!((anchored.panel_x, anchored.panel_y), (36, 52));
        let query = anchored.query_bounds.expect("search field");
        assert_eq!(
            raster::space_menu_target(&anchored, query.x + 8, query.y + query.height / 2),
            crate::palette::SpaceMenuTarget::Query
        );
        let row = anchored
            .rows
            .iter()
            .find(|row| row.global == 1)
            .expect("scorecard");
        let row_x = anchored.panel_x + 16;
        let row_y = row.y + anchored.geom.row_pitch_px / 2;
        assert_eq!(
            raster::space_menu_target(&anchored, row_x, row_y),
            crate::palette::SpaceMenuTarget::Row(1)
        );
        assert_eq!(
            raster::space_menu_target(&anchored, 0, 0),
            crate::palette::SpaceMenuTarget::Outside
        );
        let spaces: Vec<crate::palette::SpacePickerRow> = rows
            .iter()
            .enumerate()
            .map(|(index, row)| crate::palette::SpacePickerRow {
                name: row.name.clone(),
                sessions: 2,
                saved_at_unix: index as u64,
            })
            .collect();
        let mut picker = crate::palette::SpacePicker::new(crate::palette::SpacePickerKind::Open);
        picker.query_focused = false;
        assert_eq!(
            picker.pointer(
                raster::space_menu_target(&anchored, query.x + 8, query.y + 2),
                &spaces
            ),
            crate::palette::SpacePickerVerdict::Consumed
        );
        assert!(picker.query_focused);
        assert_eq!(
            picker.pointer(raster::space_menu_target(&anchored, row_x, row_y), &spaces),
            crate::palette::SpacePickerVerdict::Open("scorecard".into())
        );
        let mut picker = crate::palette::SpacePicker::new(crate::palette::SpacePickerKind::Open);
        assert_eq!(
            picker.pointer(raster::space_menu_target(&anchored, 0, 0), &spaces),
            crate::palette::SpacePickerVerdict::Close
        );

        let backdrop = pack_argb(255, [210, 48, 32]);
        let mut frosted = vec![backdrop; width * height];
        palette(
            &font,
            &graphite::DARK,
            chrome,
            [98, 168, 255],
            &frame,
            OverlaySurface::from_window(0.72, 8, true),
            &mut frosted,
            width,
            height,
            None,
            Some((36, 52)),
        );
        let sample = row_y * width + row_x;
        assert_eq!(
            frosted[sample], opaque[sample],
            "the hovered row paints the same highlight through translucency"
        );
        assert_ne!(frosted[sample], backdrop);
    }

    fn write_space_menu_png(path: &std::path::Path, pixels: &[u32], width: usize, height: usize) {
        let file = std::fs::File::create(path).expect("space menu still");
        let mut encoder = png::Encoder::new(file, width as u32, height as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("png header");
        let mut rgba = vec![0u8; width * height * 4];
        for (index, pixel) in pixels.iter().enumerate() {
            rgba[index * 4] = ((pixel >> 16) & 0xff) as u8;
            rgba[index * 4 + 1] = ((pixel >> 8) & 0xff) as u8;
            rgba[index * 4 + 2] = (pixel & 0xff) as u8;
            rgba[index * 4 + 3] = ((pixel >> 24) & 0xff) as u8;
        }
        writer.write_image_data(&rgba).expect("png data");
    }

    fn crop_panel(
        src: &[u32],
        stride: usize,
        layout: &PaletteLayout,
        pad: usize,
    ) -> (Vec<u32>, usize, usize) {
        let x0 = layout.panel_x.saturating_sub(pad);
        let y0 = layout.panel_y.saturating_sub(pad);
        let x1 = layout
            .panel_x
            .saturating_add(layout.panel_w)
            .saturating_add(pad)
            .min(stride);
        let height = src.len() / stride;
        let y1 = layout
            .panel_y
            .saturating_add(layout.panel_h)
            .saturating_add(pad)
            .min(height);
        let width = x1.saturating_sub(x0);
        let crop_h = y1.saturating_sub(y0);
        let mut out = vec![0; width * crop_h];
        for row in 0..crop_h {
            let start = (y0 + row) * stride + x0;
            out[row * width..(row + 1) * width].copy_from_slice(&src[start..start + width]);
        }
        (out, width, crop_h)
    }

    fn shot_rows() -> Vec<PaletteRow> {
        let names = [
            "cairn",
            "scorecard",
            "rookrunner",
            "Prismattyc",
            "Codemap",
            "Dogfood",
        ];
        (0..18)
            .map(|index| {
                let name = names
                    .get(index)
                    .map(|name| (*name).to_string())
                    .unwrap_or_else(|| format!("space-{index}"));
                PaletteRow::plain(name, "2 sessions".into(), String::new())
            })
            .collect()
    }

    fn shot_backdrop(width: usize, height: usize, split: bool) -> Vec<u32> {
        let warm = pack_argb(255, [48, 36, 28]);
        let cool = pack_argb(255, [24, 36, 64]);
        let red = pack_argb(255, [210, 48, 32]);
        let blue = pack_argb(255, [32, 64, 210]);
        (0..height)
            .flat_map(|y| {
                let color = if split {
                    if y < height / 2 {
                        red
                    } else {
                        blue
                    }
                } else if y < height / 2 {
                    warm
                } else {
                    cool
                };
                std::iter::repeat_n(color, width)
            })
            .collect()
    }

    /// Still frames for issue #170. Set `PRISMATTYC_SPACE_MENU_SHOTS` to the
    /// output directory. The menu is cropped with a margin so the fixed panel
    /// and the backdrop around it stay visible.
    #[test]
    fn space_menu_stills_when_dump_is_set() {
        let Some(dir) = std::env::var_os("PRISMATTYC_SPACE_MENU_SHOTS") else {
            return;
        };
        let Ok(font) = FontMetrics::load(14.0) else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).expect("shot directory");
        let rows = shot_rows();
        let sections = [crate::raster::PaletteSection {
            header: "OPEN SPACE",
            subtitle: "",
            rows: &rows,
        }];
        let footer = "Click or Enter open · Esc close · ↑↓/wheel move";
        let width = 1280;
        let height = 800;
        let chrome = graphite_chrome();
        let mut frame = PaletteFrame {
            layout_mode: PaletteLayoutMode::FixedSize,
            query: Some(""),
            query_focused: true,
            chips: None,
            sections: &sections,
            selected: 1,
            scroll: 0,
            detail: None,
            footer,
        };

        let mut graphite_plain = shot_backdrop(width, height, false);
        let graphite_hover = palette(
            &font,
            &graphite::DARK,
            chrome,
            [98, 168, 255],
            &frame,
            OverlaySurface::default(),
            &mut graphite_plain,
            width,
            height,
            None,
            Some((48, 64)),
        )
        .expect("graphite hover");
        let (pixels, crop_w, crop_h) = crop_panel(&graphite_plain, width, &graphite_hover, 28);
        write_space_menu_png(&dir.join("graphite-hover.png"), &pixels, crop_w, crop_h);

        let mut graphite_frost = shot_backdrop(width, height, true);
        let graphite_frosted = palette(
            &font,
            &graphite::DARK,
            chrome,
            [98, 168, 255],
            &frame,
            OverlaySurface::from_window(0.72, 8, true),
            &mut graphite_frost,
            width,
            height,
            None,
            Some((48, 64)),
        )
        .expect("graphite translucent");
        assert_eq!(
            (graphite_frosted.panel_w, graphite_frosted.panel_h),
            (graphite_hover.panel_w, graphite_hover.panel_h)
        );
        let (pixels, crop_w, crop_h) = crop_panel(&graphite_frost, width, &graphite_frosted, 28);
        write_space_menu_png(
            &dir.join("graphite-translucent.png"),
            &pixels,
            crop_w,
            crop_h,
        );

        frame.scroll = 8;
        frame.selected = 8;
        let mut graphite_scrolled_buf = shot_backdrop(width, height, false);
        let graphite_scrolled = palette(
            &font,
            &graphite::DARK,
            chrome,
            [98, 168, 255],
            &frame,
            OverlaySurface::default(),
            &mut graphite_scrolled_buf,
            width,
            height,
            None,
            Some((48, 64)),
        )
        .expect("graphite scrolled");
        assert_eq!(
            (graphite_scrolled.panel_w, graphite_scrolled.panel_h),
            (graphite_hover.panel_w, graphite_hover.panel_h),
            "graphite menu keeps one size while the list scrolls"
        );
        assert!(graphite_scrolled.start > 0);
        let (pixels, crop_w, crop_h) =
            crop_panel(&graphite_scrolled_buf, width, &graphite_scrolled, 28);
        write_space_menu_png(&dir.join("graphite-scrolled.png"), &pixels, crop_w, crop_h);

        frame.scroll = 0;
        frame.selected = 1;
        let theme = crate::theme::default_theme();
        let mut classic_plain = shot_backdrop(width, height, false);
        let classic_hover = crate::raster::rasterize_palette(
            &font,
            &frame,
            theme,
            OverlaySurface::default(),
            &mut classic_plain,
            width,
            height,
            [98, 168, 255],
        )
        .expect("classic hover");
        let (pixels, crop_w, crop_h) = crop_panel(&classic_plain, width, &classic_hover, 28);
        write_space_menu_png(&dir.join("classic-hover.png"), &pixels, crop_w, crop_h);

        let mut classic_frost = shot_backdrop(width, height, true);
        let classic_frosted = crate::raster::rasterize_palette(
            &font,
            &frame,
            theme,
            OverlaySurface::from_window(0.72, 8, true),
            &mut classic_frost,
            width,
            height,
            [98, 168, 255],
        )
        .expect("classic translucent");
        assert_eq!(
            (classic_frosted.panel_w, classic_frosted.panel_h),
            (classic_hover.panel_w, classic_hover.panel_h)
        );
        let (pixels, crop_w, crop_h) = crop_panel(&classic_frost, width, &classic_frosted, 28);
        write_space_menu_png(
            &dir.join("classic-translucent.png"),
            &pixels,
            crop_w,
            crop_h,
        );

        frame.scroll = 8;
        frame.selected = 8;
        let mut classic_scrolled_buf = shot_backdrop(width, height, false);
        let classic_scrolled = crate::raster::rasterize_palette(
            &font,
            &frame,
            theme,
            OverlaySurface::default(),
            &mut classic_scrolled_buf,
            width,
            height,
            [98, 168, 255],
        )
        .expect("classic scrolled");
        assert_eq!(
            (classic_scrolled.panel_w, classic_scrolled.panel_h),
            (classic_hover.panel_w, classic_hover.panel_h),
            "classic menu keeps one size while the list scrolls"
        );
        assert!(classic_scrolled.start > 0);
        let (pixels, crop_w, crop_h) =
            crop_panel(&classic_scrolled_buf, width, &classic_scrolled, 28);
        write_space_menu_png(&dir.join("classic-scrolled.png"), &pixels, crop_w, crop_h);
    }

    #[test]
    fn theme_picker_geometry_is_fixed_and_scrolled_hits_are_absolute() {
        let chrome = graphite_chrome();
        let short = theme_picker_layout(chrome, 3, 0, 1280, 800).expect("dialog fits");
        let long = theme_picker_layout(chrome, 80, 20, 1280, 800).expect("dialog fits");
        assert_eq!(short.panel, long.panel);
        assert_eq!(short.list, long.list);
        assert_eq!(short.visible_rows, long.visible_rows);
        assert!(long.scroll > 0);
        assert_eq!(
            theme_picker_hit(
                chrome,
                80,
                long.scroll,
                1280,
                800,
                long.list.x + long.list.w / 2,
                long.list.y + long.row_h / 2,
            ),
            Some(ThemePickerHit::Row(long.scroll))
        );
        assert_eq!(
            theme_picker_hit(
                chrome,
                80,
                long.scroll,
                1280,
                800,
                long.close.x + long.close.w / 2,
                long.close.y + long.close.h / 2,
            ),
            Some(ThemePickerHit::Close)
        );
    }

    #[test]
    fn translucent_graphite_panel_keeps_rounded_corners_clear() {
        let background = pack_argb(255, [210, 80, 40]);
        let mut buffer = vec![background; 24 * 24];
        raster::paint_overlay_surface_rounded(
            &mut buffer,
            24,
            2,
            2,
            20,
            20,
            8.0,
            [20, 24, 30],
            OverlaySurface {
                opacity: 0.5,
                blur_radius: 0,
            },
        );
        assert_eq!(buffer[2 * 24 + 2], background, "outer corner remains clear");
        assert_ne!(buffer[12 * 24 + 12], background, "panel center is blended");
    }

    #[test]
    fn palette_and_theme_picker_render_dark_light_and_translucent_surfaces() {
        let Ok(font) = FontMetrics::load(14.0) else {
            return;
        };
        let chrome = graphite_chrome();
        let labels: Vec<_> = (0..30).map(|index| format!("Theme {index}")).collect();
        let rows: Vec<_> = labels
            .iter()
            .enumerate()
            .map(|(index, label)| ThemePickerRow {
                label,
                branch: index % 7 == 0,
            })
            .collect();
        let palette_rows = vec![PaletteRow::plain(
            "Open settings".into(),
            "Change host preferences".into(),
            "⌘,".into(),
        )];
        let sections = [crate::raster::PaletteSection {
            header: "MATCHES",
            subtitle: "settings",
            rows: &palette_rows,
        }];
        let labels = ["All", "Actions"];
        let frame = PaletteFrame {
            layout_mode: PaletteLayoutMode::FixedHeight,
            query: Some("settings"),
            query_focused: true,
            chips: Some((&labels, 0)),
            sections: &sections,
            selected: 0,
            scroll: 0,
            detail: None,
            footer: "Enter run · Esc close",
        };
        let mut themes = Vec::new();
        for variant in [ThemeVariant::Dark, ThemeVariant::Light] {
            let preview = crate::theme::builtins()
                .iter()
                .find(|theme| theme.variant == variant)
                .expect("built-in theme variant")
                .clone();
            let mut buffer = vec![pack_argb(255, [220, 32, 32]); 1280 * 800];
            let palette_layout = palette(
                &font,
                graphite::tokens(variant),
                chrome,
                [98, 168, 255],
                &frame,
                OverlaySurface {
                    opacity: 0.68,
                    blur_radius: 0,
                },
                &mut buffer,
                1280,
                800,
                Some(1),
                None,
            )
            .expect("palette render path");
            assert!(palette_layout.panel_w > 0 && palette_layout.panel_h > 0);
            let picker_layout = theme_picker(
                chrome,
                graphite::tokens(variant),
                &rows,
                Some(4),
                0,
                &preview,
                "Up/Down · Enter apply · Esc cancel",
                OverlaySurface {
                    opacity: 0.68,
                    blur_radius: 0,
                },
                &mut buffer,
                1280,
                800,
                [98, 168, 255],
                Some(4),
                false,
            )
            .expect("theme picker render path");
            let center = (picker_layout.panel.y + picker_layout.panel.h / 2) * 1280
                + picker_layout.panel.x
                + picker_layout.panel.w / 2;
            assert_ne!(buffer[center], pack_argb(255, [220, 32, 32]));
            themes.push(buffer[center]);
        }
        assert_ne!(
            themes[0], themes[1],
            "dark and light panels use their tokens"
        );
    }

    #[test]
    fn splash_uses_graphite_tokens_and_blends_the_ground() {
        let Ok(font) = FontMetrics::load(14.0) else {
            return;
        };
        let chrome = graphite_chrome();
        let page = crate::splash::Page::Main;
        let animation_ms = prismattyc_core::splash::SETTLED_MS + 2_000;
        let (width, height) = (1100, 640);
        let fitted = crate::splash::layout_fit(
            page,
            "0.3.0",
            0,
            Some(animation_ms),
            false,
            width / font.cell_w,
            height / font.cell_h,
        );
        assert_eq!(fitted.fit, crate::splash::Fit::Full);
        let backdrop = [180, 42, 76];
        let mut dark = vec![pack_argb(255, backdrop); width * height];
        splash(
            &font,
            chrome,
            &graphite::DARK,
            &fitted,
            Some(animation_ms),
            OverlaySurface {
                opacity: 0.72,
                blur_radius: 0,
            },
            &mut dark,
            width,
            height,
            [98, 168, 255],
        );
        assert_ne!(dark[0], pack_argb(255, backdrop));

        let mut light = vec![pack_argb(255, backdrop); width * height];
        splash(
            &font,
            chrome,
            &graphite::LIGHT,
            &fitted,
            None,
            OverlaySurface::default(),
            &mut light,
            width,
            height,
            [98, 168, 255],
        );
        assert_ne!(
            dark[0], light[0],
            "Graphite variants use different ground tokens"
        );
        assert_ne!(dark, light, "splash text and background follow the variant");

        let mut later = vec![pack_argb(255, backdrop); width * height];
        splash(
            &font,
            chrome,
            &graphite::DARK,
            &fitted,
            Some(animation_ms + 1_500),
            OverlaySurface {
                opacity: 0.72,
                blur_radius: 0,
            },
            &mut later,
            width,
            height,
            [98, 168, 255],
        );
        assert!(
            dark.iter().zip(&later).any(|(early, late)| early != late),
            "the Graphite flare responds to the splash clock"
        );
    }

    #[test]
    fn walkthrough_caption_uses_graphite_surface_and_hover_treatment() {
        let Ok(font) = FontMetrics::load(14.0) else {
            return;
        };
        let chrome = graphite_chrome();
        let view = crate::walkthrough::CaptionView {
            caption: "Open the command palette".into(),
            line2: "Ctrl+Shift+P".into(),
            show_me: true,
            skip: true,
        };
        let band = crate::walkthrough::caption_band(
            (100, 100, 900, 500),
            font.cell_w,
            font.cell_h,
            chrome.px(8.0),
            &view,
        )
        .expect("caption band fits");
        let (width, height) = (1200, 800);
        let backdrop = pack_argb(255, [180, 42, 76]);
        let mut idle = vec![backdrop; width * height];
        walkthrough_caption(
            &font,
            chrome,
            &graphite::DARK,
            &view,
            band,
            OverlaySurface {
                opacity: 0.76,
                blur_radius: 0,
            },
            &mut idle,
            width,
            [98, 168, 255],
            None,
        );
        let panel_center = (band.y + band.h / 2) * width + band.x + band.w / 2;
        let surface_opacity = 0.76 * f32::from(crate::walkthrough::CAPTION_ALPHA) / 255.0;
        let shadow_rgb = raster::mix_rgb(
            [180, 42, 76],
            [0, 0, 0],
            raster::opacity_to_weight(surface_opacity * 0.22),
        );
        let expected_panel = raster::mix_rgb(
            shadow_rgb,
            graphite::DARK.panel,
            raster::opacity_to_weight(surface_opacity),
        );
        assert_eq!(
            idle[panel_center],
            pack_argb(255, expected_panel),
            "the translucent caption blends over its existing surface"
        );

        let mut hovered = vec![backdrop; width * height];
        walkthrough_caption(
            &font,
            chrome,
            &graphite::DARK,
            &view,
            band,
            OverlaySurface {
                opacity: 0.76,
                blur_radius: 0,
            },
            &mut hovered,
            width,
            [98, 168, 255],
            Some(crate::walkthrough::CaptionHit::Skip),
        );
        assert_ne!(
            idle, hovered,
            "hovering a clickable caption control is visible"
        );

        let mut light = vec![backdrop; width * height];
        walkthrough_caption(
            &font,
            chrome,
            &graphite::LIGHT,
            &view,
            band,
            OverlaySurface::default(),
            &mut light,
            width,
            [98, 168, 255],
            None,
        );
        assert_ne!(
            idle, light,
            "caption panel and text follow dark/light tokens"
        );
    }

    fn focus_and_bar_runs() -> Vec<LegendRun> {
        vec![
            LegendRun::Text("Prismattyc [1]".into()),
            LegendRun::Keys {
                caps: vec!["C-S-[".into(), "C-S-]".into()],
                caption: "color".into(),
            },
            LegendRun::Keys {
                caps: vec!["C-S-B".into()],
                caption: "bars".into(),
            },
        ]
    }

    fn paint_legend(variant: ThemeVariant, stride: usize) -> (Vec<u32>, LegendPaint) {
        let height = 48;
        let mut buffer = vec![pack_argb(255, [255, 0, 0]); stride * height];
        let paint = legend_keys(
            graphite_chrome(),
            graphite::tokens(variant),
            &focus_and_bar_runs(),
            &mut buffer,
            stride,
            height,
            1,
            255,
        );
        (buffer, paint)
    }

    #[test]
    fn legend_keys_draw_focus_color_and_bar_keycaps() {
        let stride = 2400;
        let (buffer, paint) = paint_legend(ThemeVariant::Dark, stride);
        let labels: Vec<&str> = paint.chips.iter().map(|chip| chip.label.as_str()).collect();
        assert_eq!(labels, ["C-S-[", "C-S-]", "C-S-B"]);
        assert_eq!(paint.captions, ["color", "bars"]);
        let key = pack_argb(255, graphite::DARK.key);
        let line = pack_argb(255, graphite::DARK.key_line);
        let bar = pack_argb(255, graphite::DARK.status_bar);
        for chip in &paint.chips {
            assert!(chip.rect.right() <= stride, "chip stays inside the row");
            let mid_y = chip.rect.y + chip.rect.h / 2;
            assert_eq!(
                buffer[mid_y * stride + chip.rect.x],
                line,
                "keycap {} keeps its outline",
                chip.label
            );
            let fill = chip.rect.y.saturating_add(2)
                ..chip.rect.y.saturating_add(chip.rect.h.saturating_sub(2));
            let filled = fill
                .map(|y| {
                    (chip.rect.x.saturating_add(2)..chip.rect.right().saturating_sub(2))
                        .filter(|x| buffer[y * stride + x] == key)
                        .count()
                })
                .sum::<usize>();
            assert!(
                filled > chip.rect.w,
                "keycap {} has a solid key fill",
                chip.label
            );
        }
        let left = &paint.chips[0].rect;
        let right = &paint.chips[1].rect;
        assert!(right.x > left.right(), "[ and ] are separate chips");
        let gap_x = left.right() + (right.x - left.right()) / 2;
        let gap_y = left.y + left.h / 2;
        assert_eq!(
            buffer[gap_y * stride + gap_x],
            bar,
            "the focus-color chips are separated by the legend bar"
        );
        let bars_index = paint
            .chips
            .iter()
            .position(|chip| chip.label == "C-S-B")
            .expect("bar chip");
        assert!(paint.chips[bars_index].rect.x > right.right());

        let (light, light_paint) = paint_legend(ThemeVariant::Light, stride);
        assert_eq!(
            light_paint
                .chips
                .iter()
                .map(|chip| chip.label.as_str())
                .collect::<Vec<_>>(),
            ["C-S-[", "C-S-]", "C-S-B"]
        );
        let light_key = pack_argb(255, graphite::LIGHT.key);
        let chip = &light_paint.chips[2];
        let mid_y = chip.rect.y + chip.rect.h / 2;
        assert_eq!(light[mid_y * stride + chip.rect.x + 2], light_key);
    }

    #[test]
    fn legend_keys_drop_a_shortcut_that_does_not_fit() {
        let expected = ["C-S-[", "C-S-]", "C-S-B"];
        let mut saw_pair = false;
        for stride in (40..900).step_by(5) {
            let (buffer, paint) = paint_legend(ThemeVariant::Dark, stride);
            let labels: Vec<&str> = paint.chips.iter().map(|chip| chip.label.as_str()).collect();
            assert_eq!(
                labels,
                &expected[..labels.len()],
                "clipped row keeps a prefix of whole shortcuts at width {stride}"
            );
            assert_ne!(
                labels,
                ["C-S-["],
                "the focus-color pair is not split across the edge"
            );
            let key = pack_argb(255, graphite::DARK.key);
            for (index, pixel) in buffer.iter().enumerate() {
                if *pixel != key {
                    continue;
                }
                let x = index % stride;
                let y = index / stride;
                assert!(
                    paint.chips.iter().any(|chip| chip.rect.contains(x, y)),
                    "key fill outside a chip at {x},{y} width {stride}"
                );
            }
            if labels.len() >= 2 {
                saw_pair = true;
            }
            if labels.len() == 3 {
                break;
            }
        }
        assert!(saw_pair, "a wider row shows both focus-color keycaps");
    }

    #[test]
    fn legend_notice_does_not_draw_keycaps() {
        let stride = 2400;
        let height = 48;
        let mut buffer = vec![pack_argb(255, [255, 0, 0]); stride * height];
        legend(
            graphite_chrome(),
            &graphite::DARK,
            " Prismattyc [1] | C-S-[/] color | C-S-B bars | Alt+arrow",
            &mut buffer,
            stride,
            height,
            1,
            255,
        );
        let key = pack_argb(255, graphite::DARK.key);
        let line = pack_argb(255, graphite::DARK.key_line);
        assert!(buffer.iter().all(|pixel| *pixel != key && *pixel != line));
    }

    #[test]
    fn rail_context_menu_rows_paint_like_other_graphite_menus() {
        use crate::palette::{ContextMenuKind, PaletteRow};
        use crate::rail_context_menu;
        let Ok(font) = FontMetrics::load(14.0) else {
            return;
        };
        let chrome = graphite_chrome();
        let rows: Vec<PaletteRow> = (0..rail_context_menu::RAIL_SPACE_ROWS)
            .filter_map(|index| {
                rail_context_menu::space_label(index).map(|(label, describe)| {
                    PaletteRow::plain(label.to_string(), describe.to_string(), String::new())
                })
            })
            .collect();
        assert_eq!(rows.len(), rail_context_menu::RAIL_SPACE_ROWS);
        assert_eq!(rows[4].name, "Close space…");
        let sections = [crate::raster::PaletteSection {
            header: "cairn · space",
            subtitle: "",
            rows: &rows,
        }];
        let frame = PaletteFrame {
            layout_mode: PaletteLayoutMode::ContentFit,
            query: None,
            query_focused: false,
            chips: None,
            sections: &sections,
            selected: 0,
            scroll: 0,
            detail: None,
            footer: "Enter activate · Esc close",
        };
        let width = 640;
        let height = 400;
        let mut buffer = vec![pack_argb(255, [16, 18, 22]); width * height];
        let layout = palette(
            &font,
            &graphite::DARK,
            chrome,
            [98, 168, 255],
            &frame,
            OverlaySurface::default(),
            &mut buffer,
            width,
            height,
            None,
            Some((24, 40)),
        )
        .expect("rail context menu");
        assert!(
            layout.rows.len() >= rail_context_menu::row_count(ContextMenuKind::RailSpace).unwrap(),
            "every rail space action is painted"
        );
    }
}
