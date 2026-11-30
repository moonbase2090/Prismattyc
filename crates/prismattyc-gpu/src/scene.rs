//! Paint lists consumed by the renderer. Coordinates are window pixels.

use std::sync::Arc;

/// Straight RGBA ink. `a == 0` skips the quad.
#[derive(Clone, Debug)]
pub struct CoverageInk {
    pub pixels: Arc<[u8]>,
    pub width: u32,
    pub height: u32,
    /// Bitmap origin relative to the cell origin.
    pub ox: i32,
    pub oy: i32,
    /// Half-open clip relative to the cell origin.
    pub clip: [i32; 4],
}

#[derive(Clone, Debug)]
pub struct ColorInk {
    pub pixels: Arc<[u8]>,
    pub width: u32,
    pub height: u32,
    pub ox: i32,
    pub oy: i32,
    pub clip: [i32; 4],
}

#[derive(Clone, Debug)]
pub enum GlyphInk {
    Coverage(CoverageInk),
    Color(ColorInk),
}

impl GlyphInk {
    pub fn width(&self) -> u32 {
        match self {
            Self::Coverage(ink) => ink.width,
            Self::Color(ink) => ink.width,
        }
    }

    pub fn height(&self) -> u32 {
        match self {
            Self::Coverage(ink) => ink.height,
            Self::Color(ink) => ink.height,
        }
    }

    pub fn origin(&self) -> (i32, i32) {
        match self {
            Self::Coverage(ink) => (ink.ox, ink.oy),
            Self::Color(ink) => (ink.ox, ink.oy),
        }
    }

    pub fn clip(&self) -> [i32; 4] {
        match self {
            Self::Coverage(ink) => ink.clip,
            Self::Color(ink) => ink.clip,
        }
    }

    pub fn pixels(&self) -> &[u8] {
        match self {
            Self::Coverage(ink) => &ink.pixels,
            Self::Color(ink) => &ink.pixels,
        }
    }

    pub fn is_color(&self) -> bool {
        matches!(self, Self::Color(_))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decoration {
    None,
    Single,
    Double,
    Dotted,
    Dashed,
    Curly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorShape {
    Block,
    Underline,
    Bar,
}

#[derive(Clone, Debug)]
pub struct CellPaint {
    pub cols: u16,
    /// Straight RGBA. Alpha 0 leaves the cleared pane pixel.
    pub bg: [u8; 4],
    pub fg: [u8; 4],
    pub glyphs: Vec<GlyphInk>,
    pub underline: Decoration,
    pub underline_rgb: [u8; 3],
    pub strike: bool,
}

#[derive(Clone, Debug)]
pub struct ImagePaint {
    pub id: u64,
    pub rgba: Arc<[u8]>,
    pub src_w: u32,
    pub src_h: u32,
    pub src_x: u32,
    pub src_y: u32,
    pub src_span_w: u32,
    pub src_span_h: u32,
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

#[derive(Clone, Debug)]
pub struct CursorPaint {
    pub x: i32,
    pub y: i32,
    pub cell_w: u32,
    pub cell_h: u32,
    pub shape: CursorShape,
    pub color: [u8; 3],
    pub text_rgb: [u8; 3],
    pub glyphs: Vec<GlyphInk>,
}

/// One terminal pane. `cells` is row-major for `dirty_rows` only.
#[derive(Clone, Debug)]
pub struct PanePaint {
    pub id: u64,
    pub origin_x: i32,
    pub origin_y: i32,
    pub cell_w: u32,
    pub cell_h: u32,
    pub columns: u16,
    pub rows: u16,
    pub dirty_rows: Vec<u16>,
    pub cells: Vec<CellPaint>,
    pub cursor: Option<CursorPaint>,
    pub images: Vec<ImagePaint>,
    /// Redraw every cell. Also set after a scroll, because the retained
    /// texture cannot replay a CPU row blit.
    pub full: bool,
}

#[derive(Clone, Debug)]
pub struct FramePaint {
    pub width: u32,
    pub height: u32,
    /// Drop the retained pane texture before drawing.
    pub reset: bool,
    pub panes: Vec<PanePaint>,
    /// Straight RGBA over the pane layer. Alpha 0 keeps the pane pixel.
    pub chrome_rgba: Option<Vec<u8>>,
}
