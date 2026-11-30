//! Build a GPU pane scene from a classic terminal grid.
//!
//! Chrome stays in the CPU framebuffer. This module only describes the cells,
//! cursor, and images that the GPU atlas draws inside a pane.

use std::sync::Arc;

use prismattyc_core::{CellRange, Color, Cursor, Screen, UnderlineStyle};
use prismattyc_emulator::{CursorShape as EmuCursor, PlacedImage};
use prismattyc_gpu::{
    CellPaint, ColorInk, CoverageInk, CursorPaint, CursorShape, Decoration, GlyphInk as GpuInk,
    ImagePaint, PanePaint,
};

use crate::raster::{self, FontMetrics, GlyphInk, ScreenPaint, OPAQUE_ALPHA};
use crate::theme::Theme;

pub(crate) struct PaneSource<'a> {
    pub screen: &'a Screen,
    pub font: &'a FontMetrics,
    pub theme: &'a Theme,
    pub paint: ScreenPaint,
    pub cursor_visible: bool,
    pub cursor_shape: EmuCursor,
    pub scroll: usize,
    pub selection: Option<CellRange>,
    pub images: &'a [PlacedImage],
    pub scrolled_lines: u64,
    pub ligatures: bool,
    pub features: &'a [String],
    pub origin_x: i32,
    pub origin_y: i32,
    pub clip_w: i32,
    pub clip_h: i32,
    pub dirty_rows: &'a [usize],
    pub full: bool,
    pub id: u64,
}

pub(crate) fn record_pane(source: PaneSource<'_>) -> PanePaint {
    let columns = source.screen.columns() as u16;
    let rows = source.screen.rows() as u16;
    let dirty: Vec<u16> = if source.full {
        (0..rows).collect()
    } else {
        source
            .dirty_rows
            .iter()
            .copied()
            .filter(|row| *row < rows as usize)
            .map(|row| row as u16)
            .collect()
    };
    let mut cells = Vec::with_capacity(dirty.len() * columns as usize);
    for row in &dirty {
        cells.extend(row_cells(&source, *row as usize));
    }
    let cursor = cursor_paint(&source);
    let images = image_paints(&source);
    PanePaint {
        id: source.id,
        origin_x: source.origin_x,
        origin_y: source.origin_y,
        cell_w: source.font.cell_w as u32,
        cell_h: source.font.cell_h as u32,
        columns,
        rows,
        dirty_rows: dirty,
        cells,
        cursor,
        images,
        full: source.full,
    }
}

fn row_cells(source: &PaneSource<'_>, row: usize) -> Vec<CellPaint> {
    let cols = source.screen.columns();
    let scroll = source.scroll.min(source.screen.max_view_scroll());
    let cursor = source.screen.cursor();
    let mut graphemes = Vec::with_capacity(cols);
    let mut paints = Vec::with_capacity(cols);
    for col in 0..cols {
        let cell = source.screen.view_cell(scroll, row, col);
        let mut grapheme = String::new();
        cell.write_grapheme_into(&mut grapheme);
        graphemes.push(grapheme);
        paints.push(cell_paint(source, row, col, scroll, cursor));
    }
    if source.ligatures {
        apply_ligatures(source, row, scroll, cursor, &graphemes, &mut paints);
    }
    paints
}

fn cell_paint(
    source: &PaneSource<'_>,
    row: usize,
    col: usize,
    scroll: usize,
    cursor: Cursor,
) -> CellPaint {
    let cell = source.screen.view_cell(scroll, row, col);
    let _ = cursor;
    if cell.wide_cont {
        return CellPaint {
            cols: 1,
            bg: [0, 0, 0, 0],
            fg: [0, 0, 0, 0],
            glyphs: Vec::new(),
            underline: Decoration::None,
            underline_rgb: [0, 0, 0],
            strike: false,
        };
    }
    let covered = raster::image_covers_cell(source.images, source.scrolled_lines, scroll, row, col);
    let selected = source.selection.is_some_and(|range| {
        source
            .screen
            .selection_covers_abs_at_view(scroll, range, row, col)
    });
    let (mut fg, mut bg) = raster::resolve_style_colors_with_theme(source.theme, &cell.style);
    if selected {
        if let (Some(selection_fg), Some(selection_bg)) =
            (source.theme.selection_fg, source.theme.selection_bg)
        {
            fg = selection_fg;
            bg = selection_bg;
        } else {
            std::mem::swap(&mut fg, &mut bg);
        }
    }
    let mut grapheme = String::new();
    cell.write_grapheme_into(&mut grapheme);
    let ch_draw = grapheme.chars().next().unwrap_or(cell.character);
    let span = if col + 1 < source.screen.columns()
        && source.screen.view_cell(scroll, row, col + 1).wide_cont
    {
        2
    } else {
        1
    };
    let cell_bg = if ch_draw == '\u{F0E0}' {
        source.theme.default_bg
    } else {
        bg
    };
    let default_bg = cell.style.background == Color::Default && !cell.style.inverse && !selected;
    let skip_bg = source.paint.skip_default_bg && default_bg && ch_draw != '\u{F0E0}';
    let alpha = if skip_bg {
        0
    } else if default_bg {
        source.paint.default_bg_alpha
    } else {
        OPAQUE_ALPHA
    };
    let bg_rgba = if source.paint.bg_weight >= 256 || selected {
        [cell_bg[0], cell_bg[1], cell_bg[2], alpha]
    } else if source.paint.bg_weight == 0 {
        [0, 0, 0, 0]
    } else {
        let mixed = raster::mix_rgb(source.theme.pane_backdrop, cell_bg, source.paint.bg_weight);
        [mixed[0], mixed[1], mixed[2], alpha]
    };
    let x = source.origin_x + col as i32 * source.font.cell_w as i32;
    let pane_left = source.origin_x - x;
    let pane_right = source.origin_x + source.clip_w - x;
    let ink = if covered {
        None
    } else {
        raster::unshaped_cell_ink(
            source.font,
            &grapheme,
            ch_draw,
            cell.character == prismattyc_emulator::KITTY_PLACEHOLDER,
            false,
            pane_left,
            pane_right,
        )
    };
    let underline = if cell.character == prismattyc_emulator::KITTY_PLACEHOLDER {
        Decoration::None
    } else {
        decoration(raster::underline_style(&cell.style))
    };
    let underline_rgb = raster::resolve_underline_color_with_theme(source.theme, &cell.style, fg);
    CellPaint {
        cols: span,
        bg: bg_rgba,
        fg: [fg[0], fg[1], fg[2], 255],
        glyphs: ink.into_iter().map(to_gpu_ink).collect(),
        underline,
        underline_rgb,
        strike: false,
    }
}

fn apply_ligatures(
    source: &PaneSource<'_>,
    row: usize,
    scroll: usize,
    cursor: Cursor,
    graphemes: &[String],
    paints: &mut [CellPaint],
) {
    let cols = source.screen.columns();
    let mut metadata = Vec::with_capacity(cols);
    for col in 0..cols {
        let cell = source.screen.view_cell(scroll, row, col);
        let covered =
            raster::image_covers_cell(source.images, source.scrolled_lines, scroll, row, col);
        let ch_draw = graphemes[col].chars().next().unwrap_or(cell.character);
        metadata.push(raster::RunCell {
            style: cell.style,
            selected: source.selection.is_some_and(|range| {
                source
                    .screen
                    .selection_covers_abs_at_view(scroll, range, row, col)
            }),
            cursor: cursor.row == row && cursor.column == col,
            wide_cont: cell.wide_cont,
            special: cell.character == prismattyc_emulator::KITTY_PLACEHOLDER
                || ch_draw == '\u{F0E0}'
                || ch_draw == '\0'
                || covered,
            multi_scalar: graphemes[col].chars().count() != 1,
            sprite: raster::is_sprite_char(ch_draw),
            primary_covered: source.font.primary_covers(ch_draw),
        });
    }
    let y = source.origin_y + row as i32 * source.font.cell_h as i32;
    for run in raster::split_row_runs(&metadata) {
        if run.len < 2 {
            continue;
        }
        let text: String = graphemes[run.start..run.start + run.len].concat();
        let run_origin = source.origin_x + run.start as i32 * source.font.cell_w as i32;
        let run_x1 = (source.origin_x + (run.start + run.len) as i32 * source.font.cell_w as i32)
            .min(source.origin_x + source.clip_w);
        let clip_y1 = (source.origin_y + source.clip_h).min(y + source.font.cell_h as i32 + 1);
        let clip = [0, 0, run_x1 - run_origin, clip_y1 - y];
        let Some(inks) = raster::shape_run_inks(source.font, &text, run.len, source.features, clip)
        else {
            continue;
        };
        for col in run.start..run.start + run.len {
            paints[col].glyphs.clear();
        }
        for (local, ink) in inks {
            let col = run.start + local;
            if col < paints.len() {
                paints[col].glyphs.push(to_gpu_ink(ink));
            }
        }
    }
}

fn cursor_paint(source: &PaneSource<'_>) -> Option<CursorPaint> {
    if !source.cursor_visible || source.scroll != 0 {
        return None;
    }
    let cursor = source.screen.cursor();
    if cursor.row >= source.screen.rows() || cursor.column >= source.screen.columns() {
        return None;
    }
    if raster::image_covers_cell(
        source.images,
        source.scrolled_lines,
        0,
        cursor.row,
        cursor.column,
    ) {
        return None;
    }
    let cell = source.screen.view_cell(0, cursor.row, cursor.column);
    let mut grapheme = String::new();
    cell.write_grapheme_into(&mut grapheme);
    let ch_draw = grapheme.chars().next().unwrap_or(cell.character);
    let x = source.origin_x + cursor.column as i32 * source.font.cell_w as i32;
    let y = source.origin_y + cursor.row as i32 * source.font.cell_h as i32;
    let caret_bg = source.theme.cursor_bg.unwrap_or(source.theme.default_fg);
    let caret_fg = source.theme.cursor_fg.unwrap_or(source.theme.default_bg);
    let glyphs = if matches!(source.cursor_shape, EmuCursor::Block)
        && !cell.wide_cont
        && ch_draw != ' '
        && ch_draw != '\0'
        && ch_draw != prismattyc_emulator::KITTY_PLACEHOLDER
        && ch_draw != '\u{F0E0}'
    {
        raster::unshaped_cell_ink(
            source.font,
            &grapheme,
            ch_draw,
            false,
            false,
            source.origin_x - x,
            source.origin_x + source.clip_w - x,
        )
        .into_iter()
        .map(to_gpu_ink)
        .collect()
    } else {
        Vec::new()
    };
    Some(CursorPaint {
        x,
        y,
        cell_w: source.font.cell_w as u32,
        cell_h: source.font.cell_h as u32,
        shape: match source.cursor_shape {
            EmuCursor::Block => CursorShape::Block,
            EmuCursor::Underline => CursorShape::Underline,
            EmuCursor::Bar => CursorShape::Bar,
        },
        color: caret_bg,
        text_rgb: caret_fg,
        glyphs,
    })
}

fn image_paints(source: &PaneSource<'_>) -> Vec<ImagePaint> {
    let mut images = Vec::new();
    let cell_w = source.font.cell_w as i32;
    let cell_h = source.font.cell_h as i32;
    let scroll = source.scroll.min(source.screen.max_view_scroll());
    for image in source.images {
        let rel = image.anchor_abs_line as i64 - source.scrolled_lines as i64 + scroll as i64;
        if rel < 0 {
            continue;
        }
        let x = source.origin_x + image.anchor_col as i32 * cell_w;
        let y = source.origin_y + rel as i32 * cell_h;
        let w = u32::from(image.cols.max(1)).saturating_mul(source.font.cell_w as u32);
        let h = u32::from(image.rows.max(1)).saturating_mul(source.font.cell_h as u32);
        images.push(ImagePaint {
            id: u64::from(image.id),
            rgba: Arc::clone(&image.rgba),
            src_w: image.width,
            src_h: image.height,
            src_x: 0,
            src_y: 0,
            src_span_w: image.width,
            src_span_h: image.height,
            x,
            y,
            w,
            h,
        });
    }
    images
}

fn decoration(style: UnderlineStyle) -> Decoration {
    match style {
        UnderlineStyle::None => Decoration::None,
        UnderlineStyle::Single => Decoration::Single,
        UnderlineStyle::Double => Decoration::Double,
        UnderlineStyle::Dotted => Decoration::Dotted,
        UnderlineStyle::Dashed => Decoration::Dashed,
        UnderlineStyle::Curly => Decoration::Curly,
    }
}

fn to_gpu_ink(ink: GlyphInk) -> GpuInk {
    if ink.color {
        GpuInk::Color(ColorInk {
            pixels: ink.pixels,
            width: ink.width,
            height: ink.height,
            ox: ink.ox,
            oy: ink.oy,
            clip: ink.clip,
        })
    } else {
        GpuInk::Coverage(CoverageInk {
            pixels: ink.pixels,
            width: ink.width,
            height: ink.height,
            ox: ink.ox,
            oy: ink.oy,
            clip: ink.clip,
        })
    }
}

#[cfg(test)]
pub(crate) fn cpu_buffer_rgba(pixels: &[u32], width: u32, height: u32) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(pixels.len() * 4);
    for pixel in pixels.iter().take(width as usize * height as usize) {
        rgba.push(((pixel >> 16) & 0xff) as u8);
        rgba.push(((pixel >> 8) & 0xff) as u8);
        rgba.push((pixel & 0xff) as u8);
        rgba.push(((pixel >> 24) & 0xff) as u8);
    }
    rgba
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raster::{self, FontMetrics, ScreenPaint};
    use crate::theme::default_theme;
    use prismattyc_core::{CellRange, Color, Screen, Style, UnderlineStyle};
    use prismattyc_emulator::{CursorShape, PlacedImage};
    use prismattyc_gpu::{CellPaint, Decoration, FramePaint, Renderer};
    use std::sync::Arc;
    use std::time::Instant;

    fn load_font() -> FontMetrics {
        FontMetrics::load(16.0).unwrap_or_else(|_| FontMetrics::load_baked(16.0).expect("font"))
    }

    struct Shot {
        cpu: Vec<u8>,
        gpu: Vec<u8>,
        width: u32,
        height: u32,
    }

    fn compare(name: &str, cpu: &[u8], gpu: &[u8]) -> (u32, u8) {
        assert_eq!(cpu.len(), gpu.len(), "{name} size");
        let mut worst = 0u8;
        let mut bad = 0u32;
        for (left, right) in cpu.chunks_exact(4).zip(gpu.chunks_exact(4)) {
            let mut pixel_bad = false;
            for channel in 0..4 {
                let delta = left[channel].abs_diff(right[channel]);
                worst = worst.max(delta);
                if delta > 3 {
                    pixel_bad = true;
                }
            }
            if pixel_bad {
                bad += 1;
            }
        }
        assert_eq!(
            bad, 0,
            "{name} has {bad} pixels beyond tolerance (max {worst})"
        );
        (bad, worst)
    }

    fn render_screen(
        font: &FontMetrics,
        screen: &Screen,
        cursor: bool,
        shape: CursorShape,
        selection: Option<CellRange>,
        ligatures: bool,
        images: &[PlacedImage],
    ) -> Shot {
        let theme = default_theme();
        let width = screen.columns() * font.cell_w;
        let height = screen.rows() * font.cell_h;
        let mut cpu_px = vec![0u32; width * height];
        raster::rasterize_screen_at_with_theme_options(
            theme,
            screen,
            font,
            cursor,
            shape,
            0,
            selection,
            &mut cpu_px,
            width,
            0,
            0,
            width,
            height,
            ligatures,
            &[],
            ScreenPaint::default(),
            images,
            0,
        );
        raster::blit_direct_kitty_images(
            images,
            0,
            0,
            font,
            &mut cpu_px,
            width,
            0,
            0,
            width,
            height,
        );
        let pane = record_pane(PaneSource {
            screen,
            font,
            theme,
            paint: ScreenPaint::default(),
            cursor_visible: cursor,
            cursor_shape: shape,
            scroll: 0,
            selection,
            images,
            scrolled_lines: 0,
            ligatures,
            features: &[],
            origin_x: 0,
            origin_y: 0,
            clip_w: width as i32,
            clip_h: height as i32,
            dirty_rows: &[],
            full: true,
            id: 1,
        });
        let mut renderer = Renderer::open_headless().expect("headless GPU");
        let gpu = renderer
            .read_rgba(&FramePaint {
                width: width as u32,
                height: height as u32,
                reset: true,
                panes: vec![pane],
                chrome_rgba: None,
            })
            .expect("readback");
        Shot {
            cpu: cpu_buffer_rgba(&cpu_px, width as u32, height as u32),
            gpu,
            width: width as u32,
            height: height as u32,
        }
    }

    fn write_pair(dir: &std::path::Path, name: &str, shot: &Shot) {
        let gap = 8u32;
        let width = shot.width * 2 + gap;
        let mut image = vec![0u8; width as usize * shot.height as usize * 4];
        for y in 0..shot.height as usize {
            for x in 0..shot.width as usize {
                let src = (y * shot.width as usize + x) * 4;
                let left = (y * width as usize + x) * 4;
                let right = (y * width as usize + shot.width as usize + gap as usize + x) * 4;
                image[left..left + 4].copy_from_slice(&shot.cpu[src..src + 4]);
                image[right..right + 4].copy_from_slice(&shot.gpu[src..src + 4]);
            }
        }
        let path = dir.join(format!("{name}.png"));
        let file = std::fs::File::create(&path).expect("png");
        let mut encoder = png::Encoder::new(file, width, shot.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder
            .write_header()
            .expect("header")
            .write_image_data(&image)
            .expect("png data");
    }

    fn put_line(screen: &mut Screen, text: &str) {
        for ch in text.chars() {
            screen.put_char(ch);
        }
    }

    #[test]
    fn gpu_panes_match_the_cpu_rasterizer() {
        let font = load_font();
        let dir = std::path::PathBuf::from("/tmp/prismattyc-gpu-proof");
        let _ = std::fs::create_dir_all(&dir);
        let mut shots = Vec::new();

        let mut ascii = Screen::new(24, 3, 0);
        put_line(&mut ascii, "Hello, pane renderer.");
        ascii.set_cursor_position(1, 0);
        put_line(&mut ascii, "Second line _-+/=*");
        shots.push((
            "ascii",
            render_screen(&font, &ascii, false, CursorShape::Block, None, false, &[]),
        ));

        let mut wide = Screen::new(8, 2, 0);
        put_line(&mut wide, "你aあ");
        shots.push((
            "cjk",
            render_screen(&font, &wide, false, CursorShape::Block, None, false, &[]),
        ));

        let mut emoji = Screen::new(6, 1, 0);
        put_line(&mut emoji, "A😀B");
        shots.push((
            "emoji",
            render_screen(&font, &emoji, false, CursorShape::Block, None, false, &[]),
        ));

        let mut liga = Screen::new(8, 1, 0);
        put_line(&mut liga, "=> != ==");
        shots.push((
            "ligatures",
            render_screen(&font, &liga, false, CursorShape::Block, None, true, &[]),
        ));

        let mut boxes = Screen::new(6, 3, 0);
        put_line(&mut boxes, "┌─┬─┐");
        boxes.set_cursor_position(1, 0);
        put_line(&mut boxes, "│ │ │");
        boxes.set_cursor_position(2, 0);
        put_line(&mut boxes, "└─┴─┘");
        shots.push((
            "box",
            render_screen(&font, &boxes, false, CursorShape::Block, None, false, &[]),
        ));

        let mut selected = Screen::new(10, 1, 0);
        put_line(&mut selected, "select me");
        let range = CellRange {
            start_row: 0,
            start_col: 0,
            end_row: 0,
            end_col: 5,
        };
        shots.push((
            "selection",
            render_screen(
                &font,
                &selected,
                false,
                CursorShape::Block,
                Some(range),
                false,
                &[],
            ),
        ));

        let mut colored = Screen::new(12, 2, 0);
        colored.set_style(Style {
            foreground: Color::Rgb {
                r: 220,
                g: 40,
                b: 40,
            },
            background: Color::Rgb {
                r: 10,
                g: 20,
                b: 40,
            },
            underline: true,
            underline_style: UnderlineStyle::Single,
            ..Style::default()
        });
        put_line(&mut colored, "red");
        colored.set_style(Style {
            foreground: Color::Rgb {
                r: 20,
                g: 180,
                b: 80,
            },
            underline: true,
            underline_style: UnderlineStyle::Double,
            ..Style::default()
        });
        put_line(&mut colored, " green");
        shots.push((
            "colors",
            render_screen(&font, &colored, false, CursorShape::Block, None, false, &[]),
        ));

        let mut caret = Screen::new(6, 1, 0);
        put_line(&mut caret, "bar");
        caret.set_cursor_position(0, 1);
        for shape in [CursorShape::Block, CursorShape::Underline, CursorShape::Bar] {
            let name = match shape {
                CursorShape::Block => "cursor-block",
                CursorShape::Underline => "cursor-underline",
                CursorShape::Bar => "cursor-bar",
            };
            shots.push((
                name,
                render_screen(&font, &caret, true, shape, None, false, &[]),
            ));
        }

        let image = PlacedImage {
            id: 7,
            image_number: Some(7),
            placement_id: 1,
            z: 0,
            rgba: Arc::<[u8]>::from(vec![
                255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255,
            ]),
            width: 2,
            height: 2,
            cols: 2,
            rows: 1,
            anchor_abs_line: 0,
            anchor_col: 0,
        };
        let images = Screen::new(4, 2, 0);
        shots.push((
            "image",
            render_screen(
                &font,
                &images,
                false,
                CursorShape::Block,
                None,
                false,
                &[image],
            ),
        ));

        for (name, shot) in &shots {
            let (_bad, worst) = compare(name, &shot.cpu, &shot.gpu);
            eprintln!("{name}: max channel delta {worst}");
            write_pair(&dir, name, shot);
        }
    }

    #[test]
    fn a_dirty_row_uploads_only_that_row_and_keeps_the_picture() {
        let font = load_font();
        let theme = default_theme();
        let mut screen = Screen::new(8, 3, 0);
        put_line(&mut screen, "aaaa");
        screen.set_cursor_position(1, 0);
        put_line(&mut screen, "bbbb");
        screen.set_cursor_position(2, 0);
        put_line(&mut screen, "cccc");
        let width = screen.columns() * font.cell_w;
        let height = screen.rows() * font.cell_h;
        let mut renderer = Renderer::open_headless().expect("headless GPU");
        let first = record_pane(PaneSource {
            screen: &screen,
            font: &font,
            theme,
            paint: ScreenPaint::default(),
            cursor_visible: false,
            cursor_shape: CursorShape::Block,
            scroll: 0,
            selection: None,
            images: &[],
            scrolled_lines: 0,
            ligatures: false,
            features: &[],
            origin_x: 0,
            origin_y: 0,
            clip_w: width as i32,
            clip_h: height as i32,
            dirty_rows: &[],
            full: true,
            id: 3,
        });
        let _ = renderer
            .read_rgba(&FramePaint {
                width: width as u32,
                height: height as u32,
                reset: true,
                panes: vec![first],
                chrome_rgba: None,
            })
            .expect("first");
        let uploaded_full = renderer.stats().rows_uploaded;
        assert_eq!(uploaded_full, 3, "a full pane uploads every row");
        screen.set_cursor_position(1, 0);
        put_line(&mut screen, "aaaa");
        let dirty = [1usize];
        let second = record_pane(PaneSource {
            screen: &screen,
            font: &font,
            theme,
            paint: ScreenPaint::default(),
            cursor_visible: false,
            cursor_shape: CursorShape::Block,
            scroll: 0,
            selection: None,
            images: &[],
            scrolled_lines: 0,
            ligatures: false,
            features: &[],
            origin_x: 0,
            origin_y: 0,
            clip_w: width as i32,
            clip_h: height as i32,
            dirty_rows: &dirty,
            full: false,
            id: 3,
        });
        let gpu = renderer
            .read_rgba(&FramePaint {
                width: width as u32,
                height: height as u32,
                reset: false,
                panes: vec![second],
                chrome_rgba: None,
            })
            .expect("dirty");
        assert_eq!(
            renderer.stats().rows_uploaded,
            1,
            "only the dirty row is uploaded"
        );
        assert_eq!(
            renderer.stats().glyphs_uploaded,
            0,
            "repeat glyphs stay in the atlas"
        );
        let mut cpu_px = vec![0u32; width * height];
        raster::rasterize_screen_at_with_theme_options(
            theme,
            &screen,
            &font,
            false,
            CursorShape::Block,
            0,
            None,
            &mut cpu_px,
            width,
            0,
            0,
            width,
            height,
            false,
            &[],
            ScreenPaint::default(),
            &[],
            0,
        );
        let cpu = cpu_buffer_rgba(&cpu_px, width as u32, height as u32);
        compare("dirty-row", &cpu, &gpu);
    }

    #[test]
    fn strike_paints_a_midline_the_cell_background_does_not() {
        let mut renderer = Renderer::open_headless().expect("headless GPU");
        let cell = CellPaint {
            cols: 1,
            bg: [0, 0, 0, 255],
            fg: [255, 255, 255, 255],
            glyphs: Vec::new(),
            underline: Decoration::None,
            underline_rgb: [255, 255, 255],
            strike: true,
        };
        let pane = prismattyc_gpu::PanePaint {
            id: 9,
            origin_x: 0,
            origin_y: 0,
            cell_w: 8,
            cell_h: 16,
            columns: 1,
            rows: 1,
            dirty_rows: vec![0],
            cells: vec![cell],
            cursor: None,
            images: Vec::new(),
            full: true,
        };
        let gpu = renderer
            .read_rgba(&FramePaint {
                width: 8,
                height: 16,
                reset: true,
                panes: vec![pane],
                chrome_rgba: None,
            })
            .expect("strike");
        let mid = 8usize * 4;
        let row = &gpu[mid * 8..mid * 8 + 8 * 4];
        assert!(
            row.chunks_exact(4)
                .all(|px| px[0] > 200 && px[1] > 200 && px[2] > 200),
            "strike row {row:?}"
        );
        assert_eq!(
            &gpu[0..4],
            &[0, 0, 0, 255],
            "the cell top stays the background"
        );
    }

    #[test]
    fn bench_pane_frame_against_the_cpu_rasterizer() {
        let font = load_font();
        let theme = default_theme();
        let mut screen = Screen::new(80, 24, 0);
        let line: String = "The quick brown fox jumps over the lazy dog. 0123456789 ".repeat(2);
        for row in 0..24 {
            screen.set_cursor_position(row, 0);
            put_line(&mut screen, &line);
        }
        let width = screen.columns() * font.cell_w;
        let height = screen.rows() * font.cell_h;
        let rounds = 8u32;
        let mut cpu_px = vec![0u32; width * height];
        let cpu_start = Instant::now();
        let cpu_before = proc_cpu_us();
        for _ in 0..rounds {
            raster::rasterize_screen_at_with_theme_options(
                theme,
                &screen,
                &font,
                true,
                CursorShape::Block,
                0,
                None,
                &mut cpu_px,
                width,
                0,
                0,
                width,
                height,
                false,
                &[],
                ScreenPaint::default(),
                &[],
                0,
            );
        }
        let cpu_wall = cpu_start.elapsed().as_micros();
        let cpu_proc = proc_cpu_us().saturating_sub(cpu_before);
        let pane = record_pane(PaneSource {
            screen: &screen,
            font: &font,
            theme,
            paint: ScreenPaint::default(),
            cursor_visible: true,
            cursor_shape: CursorShape::Block,
            scroll: 0,
            selection: None,
            images: &[],
            scrolled_lines: 0,
            ligatures: false,
            features: &[],
            origin_x: 0,
            origin_y: 0,
            clip_w: width as i32,
            clip_h: height as i32,
            dirty_rows: &[],
            full: true,
            id: 4,
        });
        let mut renderer = Renderer::open_headless().expect("headless GPU");
        let gpu_start = Instant::now();
        let gpu_before = proc_cpu_us();
        for index in 0..rounds {
            renderer
                .draw(&FramePaint {
                    width: width as u32,
                    height: height as u32,
                    reset: index == 0,
                    panes: vec![pane.clone()],
                    chrome_rgba: None,
                })
                .expect("bench draw");
        }
        let gpu_wall = gpu_start.elapsed().as_micros();
        let gpu_proc = proc_cpu_us().saturating_sub(gpu_before);
        screen.set_cursor_position(12, 10);
        screen.put_char('X');
        let dirty = [12usize];
        let dirty_pane = record_pane(PaneSource {
            screen: &screen,
            font: &font,
            theme,
            paint: ScreenPaint::default(),
            cursor_visible: true,
            cursor_shape: CursorShape::Block,
            scroll: 0,
            selection: None,
            images: &[],
            scrolled_lines: 0,
            ligatures: false,
            features: &[],
            origin_x: 0,
            origin_y: 0,
            clip_w: width as i32,
            clip_h: height as i32,
            dirty_rows: &dirty,
            full: false,
            id: 4,
        });
        let key_start = Instant::now();
        let key_before = proc_cpu_us();
        for _ in 0..rounds {
            renderer
                .draw(&FramePaint {
                    width: width as u32,
                    height: height as u32,
                    reset: false,
                    panes: vec![dirty_pane.clone()],
                    chrome_rgba: None,
                })
                .expect("bench key");
        }
        let key_wall = key_start.elapsed().as_micros();
        let key_proc = proc_cpu_us().saturating_sub(key_before);
        let cpu_key_start = Instant::now();
        let cpu_key_before = proc_cpu_us();
        for _ in 0..rounds {
            raster::rasterize_screen_at_with_theme_options(
                theme,
                &screen,
                &font,
                true,
                CursorShape::Block,
                0,
                None,
                &mut cpu_px,
                width,
                0,
                0,
                width,
                height,
                false,
                &[],
                ScreenPaint::default(),
                &[],
                0,
            );
        }
        let cpu_key_wall = cpu_key_start.elapsed().as_micros();
        let cpu_key_proc = proc_cpu_us().saturating_sub(cpu_key_before);
        let per = |total: u128| total / u128::from(rounds);
        let report = format!(
            "platform linux x86_64 rounds {rounds}\nfull frame cpu wall us {} proc us {}\nfull frame gpu wall us {} proc us {}\nkeystroke cpu wall us {} proc us {}\nkeystroke gpu wall us {} proc us {}\n",
            per(cpu_wall),
            per(cpu_proc),
            per(gpu_wall),
            per(gpu_proc),
            per(cpu_key_wall),
            per(cpu_key_proc),
            per(key_wall),
            per(key_proc),
        );
        eprintln!("{report}");
        let _ = std::fs::write("/tmp/prismattyc-gpu-bench.txt", &report);
        assert!(cpu_wall > 0 && gpu_wall > 0);
    }

    fn proc_cpu_us() -> u128 {
        #[cfg(target_os = "linux")]
        {
            let mut usage = unsafe { std::mem::zeroed::<libc::rusage>() };
            unsafe {
                libc::getrusage(libc::RUSAGE_SELF, &mut usage);
            }
            usage.ru_utime.tv_sec as u128 * 1_000_000
                + usage.ru_utime.tv_usec as u128
                + usage.ru_stime.tv_sec as u128 * 1_000_000
                + usage.ru_stime.tv_usec as u128
        }
        #[cfg(not(target_os = "linux"))]
        {
            0
        }
    }
}
