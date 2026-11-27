use nexus_rs::screen::NEXUS_FRAME_BYTES;

use crate::error::PlatformError;
use crate::framebuffer::{Rect, Rgb};

#[derive(Clone, Copy, Debug)]
pub enum Align {
    Center,
}

#[derive(Clone, Debug)]
pub struct TextStyle {
    pub fg: Rgb,
    /// Background of the display when there is no animation underneath.
    pub bg: Rgb,
    /// Font height in pixels.
    pub px_height: u32,
    #[allow(dead_code)]
    pub align: Align,
    /// Font family; `None` is the system UI font.
    pub font: Option<String>,
    /// Where the text is laid out (centered, ellipsis if too long). Only
    /// pixels inside it are drawn.
    pub rect: Rect,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self { fg: Rgb(255, 255, 255), bg: Rgb(0, 0, 0), px_height: 30, align: Align::Center, font: None, rect: Rect::FULL }
    }
}

/// Rendered text on a transparent 640x48 layer: BGRA with premultiplied
/// alpha (color channels already multiplied by alpha), as Direct2D produces.
pub struct TextLayer {
    data: Vec<u8>,
}

impl TextLayer {
    /// Fully transparent.
    pub fn transparent() -> Self {
        Self { data: vec![0; NEXUS_FRAME_BYTES] }
    }

    pub fn data(&self) -> &[u8] {
        &self.data
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn data_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }

    /// Draw this layer over a BGRA frame ("source over"), leaving it opaque.
    pub fn composite_onto(&self, frame: &mut [u8]) {
        for (d, s) in frame.chunks_exact_mut(4).zip(self.data.chunks_exact(4)) {
            let a = s[3] as u32;
            if a == 0 {
                continue;
            }
            for i in 0..3 {
                d[i] = (s[i] as u32 + (d[i] as u32 * (255 - a) + 127) / 255).min(255) as u8;
            }
            d[3] = 0xFF;
        }
    }
}

/// Draws text with a font supplied by the operating system.
pub trait TextRasterizer {
    /// Render `text` onto a transparent layer (nothing but the glyphs is
    /// opaque), so it can be composited over anything.
    fn draw(&mut self, text: &str, style: &TextStyle) -> Result<TextLayer, PlatformError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layer_with(px: [u8; 4]) -> TextLayer {
        let mut l = TextLayer::transparent();
        l.data[..4].copy_from_slice(&px);
        l
    }

    #[test]
    fn transparent_changes_nothing() {
        let mut f = vec![10, 20, 30, 255, 1, 2, 3, 255];
        let before = f.clone();
        TextLayer::transparent().composite_onto(&mut f);
        assert_eq!(f[..8], before[..]);
    }

    #[test]
    fn opaque_replaces() {
        let mut f = vec![10, 20, 30, 255];
        layer_with([255, 255, 255, 255]).composite_onto(&mut f);
        assert_eq!(f, [255, 255, 255, 255]);
    }

    #[test]
    fn half_alpha_blends_premultiplied() {
        // 50% white over pure blue (B,G,R = 255,0,0): premultiplied white is 128.
        let mut f = vec![255, 0, 0, 255];
        layer_with([128, 128, 128, 128]).composite_onto(&mut f);
        assert_eq!(f[3], 255);
        assert_eq!(f[0], 255); // 128 + 255*127/255: blue stays saturated
        assert!((127..=129).contains(&f[1]) && (127..=129).contains(&f[2]));
    }

    #[test]
    fn never_overflows() {
        let mut f = vec![255, 255, 255, 255];
        layer_with([255, 255, 255, 200]).composite_onto(&mut f);
        assert_eq!(f, [255, 255, 255, 255]);
    }
}
