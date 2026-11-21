use crate::error::PlatformError;
use crate::framebuffer::{Framebuffer, Rgb};

#[derive(Clone, Copy, Debug)]
pub enum Align {
    Center,
}

#[derive(Clone, Copy, Debug)]
pub struct TextStyle {
    pub fg: Rgb,
    pub bg: Rgb,
    /// Font height in pixels.
    pub px_height: u32,
    pub align: Align,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self { fg: Rgb(255, 255, 255), bg: Rgb(0, 0, 0), px_height: 30, align: Align::Center }
    }
}

/// Draws text with a font supplied by the operating system.
pub trait TextRasterizer {
    /// Fills `fb` with `style.bg` and draws `text` on it.
    fn draw(&mut self, text: &str, style: &TextStyle, fb: &mut Framebuffer)
    -> Result<(), PlatformError>;
}
