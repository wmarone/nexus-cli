use nexus_rs::screen::{NEXUS_FRAME_BYTES, NEXUS_HEIGHT, NEXUS_WIDTH};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

/// A rectangle of the display, in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

impl Rect {
    /// The whole 640x48 display.
    pub const FULL: Rect = Rect { x: 0, y: 0, w: NEXUS_WIDTH, h: NEXUS_HEIGHT };

    /// Shrink by `n` pixels on every side (never below zero size).
    pub fn inset(self, n: usize) -> Rect {
        Rect {
            x: self.x + n.min(self.w / 2),
            y: self.y + n.min(self.h / 2),
            w: self.w.saturating_sub(2 * n),
            h: self.h.saturating_sub(2 * n),
        }
    }
}

/// Draw premultiplied BGRA `src` over premultiplied BGRA `dst` ("source
/// over"), pixel for pixel.
pub fn blend_premultiplied(dst: &mut [u8], src: &[u8]) {
    for (d, s) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<4>().0) {
        let keep = 255 - s[3] as u32;
        for i in 0..4 {
            d[i] = (s[i] as u32 + (d[i] as u32 * keep + 127) / 255).min(255) as u8;
        }
    }
}

/// 640x48 frame, 4 bytes per pixel in B,G,R,A order.
pub struct Framebuffer {
    data: Vec<u8>,
}

impl Framebuffer {
    pub const WIDTH: usize = NEXUS_WIDTH;
    pub const HEIGHT: usize = NEXUS_HEIGHT;
    pub const STRIDE: usize = NEXUS_WIDTH * 4;

    pub fn new(color: Rgb) -> Self {
        let mut fb = Self { data: vec![0; NEXUS_FRAME_BYTES] };
        fb.clear(color);
        fb
    }

    pub fn clear(&mut self, Rgb(r, g, b): Rgb) {
        for px in self.data.chunks_exact_mut(4) {
            px.copy_from_slice(&[b, g, r, 0xFF]);
        }
    }

    /// Out-of-bounds writes are ignored.
    #[allow(dead_code)]
    pub fn set_pixel(&mut self, x: usize, y: usize, Rgb(r, g, b): Rgb) {
        if x < Self::WIDTH && y < Self::HEIGHT {
            let i = y * Self::STRIDE + x * 4;
            self.data[i..i + 4].copy_from_slice(&[b, g, r, 0xFF]);
        }
    }

    #[allow(dead_code)]
    pub fn pixel(&self, x: usize, y: usize) -> Option<Rgb> {
        (x < Self::WIDTH && y < Self::HEIGHT).then(|| {
            let i = y * Self::STRIDE + x * 4;
            Rgb(self.data[i + 2], self.data[i + 1], self.data[i])
        })
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.data
    }

    #[allow(dead_code)]
    pub fn as_bytes_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }

    /// 32-bit BMP (bottom-up), for inspecting output without a device.
    #[allow(dead_code)]
    pub fn to_bmp(&self) -> Vec<u8> {
        bmp_from_bgra(&self.data)
    }
}

/// Encode a full BGRA frame (`NEXUS_FRAME_BYTES`) as a bottom-up 32-bit BMP.
pub fn bmp_from_bgra(data: &[u8]) -> Vec<u8> {
    {
        let size = 54 + data.len();
        let mut out = Vec::with_capacity(size);
        out.extend_from_slice(b"BM");
        out.extend_from_slice(&(size as u32).to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&54u32.to_le_bytes());
        out.extend_from_slice(&40u32.to_le_bytes());
        out.extend_from_slice(&(Framebuffer::WIDTH as i32).to_le_bytes());
        out.extend_from_slice(&(Framebuffer::HEIGHT as i32).to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&[0; 24]);
        for row in data.chunks_exact(Framebuffer::STRIDE).rev() {
            out.extend_from_slice(row);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_and_order() {
        let mut fb = Framebuffer::new(Rgb(1, 2, 3));
        assert_eq!(fb.as_bytes().len(), NEXUS_FRAME_BYTES);
        assert_eq!(&fb.as_bytes()[..4], &[3, 2, 1, 255]);
        fb.set_pixel(639, 47, Rgb(9, 8, 7));
        assert_eq!(fb.pixel(639, 47), Some(Rgb(9, 8, 7)));
        fb.set_pixel(640, 0, Rgb(0, 0, 0)); // ignored
        assert_eq!(fb.pixel(640, 0), None);
    }

    #[test]
    fn premultiplied_blending() {
        let mut d = [10, 20, 30, 255, 10, 20, 30, 255, 255, 0, 0, 255, 0, 0, 0, 0];
        blend_premultiplied(&mut d, &[0, 0, 0, 0, 1, 2, 3, 255, 128, 128, 128, 128, 0, 0, 64, 64]);
        assert_eq!(d[..4], [10, 20, 30, 255], "transparent changes nothing");
        assert_eq!(d[4..8], [1, 2, 3, 255], "opaque replaces");
        assert_eq!(d[8..12], [255, 128, 128, 255], "half over an opaque pixel stays opaque");
        assert_eq!(d[12..], [0, 0, 64, 64], "over nothing");
    }

    #[test]
    fn bmp_size() {
        assert_eq!(Framebuffer::new(Rgb(0, 0, 0)).to_bmp().len(), 54 + NEXUS_FRAME_BYTES);
    }
}
