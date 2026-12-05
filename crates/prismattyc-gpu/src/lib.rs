//! GPU renderer for terminal panes.
//!
//! Glyph outlines are stored once in an atlas. Cell backgrounds, glyphs,
//! underlines, strikes, the cursor, and images are instanced quads. Only
//! dirty rows upload new instance data. The crate does not open windows or
//! talk to a PTY, so it can be checked for `wasm32-unknown-unknown`.

mod atlas;
mod device;
mod glyphs;
mod renderer;
mod scene;

pub use device::BackendKind;
#[cfg(not(target_arch = "wasm32"))]
pub use device::{open_headless, open_present};
pub use glyphs::{rasterize_char, shape_glyph_count};
pub use renderer::{FrameStats, Renderer};
pub use scene::{
    CellPaint, ColorInk, CoverageInk, CursorPaint, CursorShape, Decoration, FramePaint, GlyphInk,
    ImagePaint, PanePaint,
};
