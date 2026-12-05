//! Outline rasterization and shaping for callers that supply font bytes.
//!
//! The desktop host usually uploads bitmaps from its own font engine so the
//! GPU picture matches the CPU rasterizer, including sprites and emoji. This
//! module is the portable path for a face that is just bytes.

use anyhow::{anyhow, Result};
use fontdue::{Font, FontSettings};

/// Coverage bitmap for one character, with its bearing relative to a cell
/// origin of `(0, baseline)`.
pub struct RasterGlyph {
    pub pixels: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub ox: i32,
    pub oy: i32,
}

pub fn rasterize_char(
    font_bytes: &[u8],
    index: u32,
    ch: char,
    px: f32,
) -> Result<Option<RasterGlyph>> {
    let font = Font::from_bytes(
        font_bytes,
        FontSettings {
            collection_index: index,
            ..FontSettings::default()
        },
    )
    .map_err(|error| anyhow!("font: {error}"))?;
    let glyph = font.lookup_glyph_index(ch);
    if glyph == 0 || ch.is_whitespace() {
        return Ok(None);
    }
    let (metrics, bitmap) = font.rasterize_indexed(glyph, px);
    if metrics.width == 0 || metrics.height == 0 || bitmap.iter().all(|cover| *cover == 0) {
        return Ok(None);
    }
    let line = font
        .horizontal_line_metrics(px)
        .ok_or_else(|| anyhow!("font has no line metrics"))?;
    let oy = line.ascent.round() as i32 - metrics.ymin - metrics.height as i32;
    Ok(Some(RasterGlyph {
        pixels: bitmap,
        width: metrics.width as u32,
        height: metrics.height as u32,
        ox: metrics.xmin,
        oy,
    }))
}

/// How many glyphs rustybuzz emits for `text` with the given feature tags.
pub fn shape_glyph_count(
    font_bytes: &[u8],
    index: u32,
    text: &str,
    features: &[&str],
) -> Result<usize> {
    let face = rustybuzz::Face::from_slice(font_bytes, index)
        .ok_or_else(|| anyhow!("face parse failed"))?;
    let parsed: Vec<rustybuzz::Feature> =
        features.iter().filter_map(|tag| tag.parse().ok()).collect();
    let mut buffer = rustybuzz::UnicodeBuffer::new();
    buffer.push_str(text);
    buffer.guess_segment_properties();
    Ok(rustybuzz::shape(&face, &parsed, buffer).glyph_infos().len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bundled_mono_letter_has_coverage() {
        let font =
            include_bytes!("../../prismattyc-host/assets/fonts/JetBrainsMonoNerdFont-Regular.ttf");
        let glyph = rasterize_char(font, 0, 'A', 16.0)
            .expect("parse")
            .expect("letter");
        assert!(glyph.width > 0 && glyph.height > 0);
        assert!(glyph.pixels.iter().any(|cover| *cover > 0));
    }

    #[test]
    fn shaping_a_pair_does_not_grow_the_glyph_count() {
        let font =
            include_bytes!("../../prismattyc-host/assets/fonts/JetBrainsMonoNerdFont-Regular.ttf");
        let liga = shape_glyph_count(font, 0, "=>", &["liga"]).expect("shape");
        let plain = shape_glyph_count(font, 0, "=>", &["-liga", "-calt"]).expect("shape");
        assert_eq!(plain, 2);
        assert!(liga <= plain);
    }
}
