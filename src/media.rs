//! Decoding of animated (and still) images into NEXUS-sized frames.
//!
//! Pure Rust, no OS facilities: GIF (`gif`), APNG/PNG (`png`) and WebP
//! (`image-webp`). The format is detected from the file's magic bytes, not its
//! extension. Anything larger than 640x48 is rejected; smaller images are
//! centered on a black background. Transparency is composited onto black.

use std::io::Cursor;
use std::path::Path;
use std::time::Duration;

use nexus_rs::screen::NEXUS_FRAME_BYTES;

use crate::error::PlatformError;
use crate::framebuffer::{Framebuffer, Rgb};

/// Frames are held in memory (~120 KiB each), so bound the total.
pub const MAX_FRAMES: usize = 2000;
/// Input files larger than this are refused before decoding.
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Delay used when a file specifies none (or a degenerate one).
const DEFAULT_DELAY: Duration = Duration::from_millis(100);
const BACKGROUND: Rgb = Rgb(0, 0, 0);

/// One full NEXUS frame (BGRA) and how long to show it.
pub struct Frame {
    pub bgra: Vec<u8>,
    pub delay: Duration,
}

/// One or more frames. A single frame is a still image.
pub struct Animation {
    pub frames: Vec<Frame>,
    /// Size of the frames when decoded natively (see `Sprite`); `None` for
    /// full 640x48 frames.
    pub native: Option<(usize, usize)>,
}

/// An image at its own size, with alpha kept, for placing inside a section.
/// `bgra` is straight (not premultiplied) alpha, `w`x`h` pixels.
pub struct Sprite {
    pub w: usize,
    pub h: usize,
    pub frames: Vec<Frame>,
}

impl Animation {
    /// A still frame, e.g. rendered text.
    pub fn still(bgra: Vec<u8>) -> Self {
        Self { frames: vec![Frame { bgra, delay: Duration::ZERO }], native: None }
    }

    fn sized(mut self, out: Output, w: usize, h: usize) -> Self {
        self.native = (out == Output::Native).then_some((w, h));
        self
    }

    pub fn is_animated(&self) -> bool {
        self.frames.len() > 1
    }

    /// Composite `layer` onto every frame. Done once up front, so the frames
    /// sent to the device already carry the text.
    pub fn overlay(&mut self, layer: &crate::text::TextLayer) {
        for f in &mut self.frames {
            layer.composite_onto(&mut f.bgra);
        }
    }
}

fn media(msg: impl Into<String>) -> PlatformError {
    PlatformError::Media(msg.into())
}

pub fn load(path: &Path) -> Result<Animation, PlatformError> {
    load_as(path, Output::Frame)
}

/// Like `load`, but each frame is the image at its own size with alpha
/// intact instead of a flattened 640x48 frame.
pub fn load_sprite(path: &Path) -> Result<Sprite, PlatformError> {
    let a = load_as(path, Output::Native)?;
    let (w, h) = a.native.expect("native decode records its size");
    Ok(Sprite { w, h, frames: a.frames })
}

fn load_as(path: &Path, out: Output) -> Result<Animation, PlatformError> {
    let meta = std::fs::metadata(path).map_err(|e| media(format!("{}: {e}", path.display())))?;
    if meta.len() > MAX_FILE_BYTES {
        return Err(media(format!("{}: file is larger than {} MiB", path.display(), MAX_FILE_BYTES >> 20)));
    }
    let data = std::fs::read(path).map_err(|e| media(format!("{}: {e}", path.display())))?;
    decode_as(&data, out).map_err(|e| match e {
        PlatformError::Media(m) => media(format!("{}: {m}", path.display())),
        other => other,
    })
}

#[cfg(test)]
pub fn decode(data: &[u8]) -> Result<Animation, PlatformError> {
    decode_as(data, Output::Frame)
}

/// What a decoder hands back for each frame.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Output {
    /// 640x48 BGRA, centered, flattened onto black.
    Frame,
    /// The image's own size, BGRA with straight alpha.
    Native,
}

fn decode_as(data: &[u8], out: Output) -> Result<Animation, PlatformError> {
    let anim = if data.starts_with(b"GIF8") {
        decode_gif(data, out)?
    } else if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        decode_png(data, out)?
    } else if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        decode_webp(data, out)?
    } else {
        return Err(media("unrecognized format (supported: GIF, PNG/APNG, WebP)"));
    };
    if anim.frames.is_empty() {
        return Err(media("no frames in file"));
    }
    Ok(anim)
}

// ---------------------------------------------------------------------------
// Shared helpers

fn check_size(w: u32, h: u32) -> Result<(), PlatformError> {
    if w == 0 || h == 0 {
        return Err(media("image has zero size"));
    }
    if w as usize > Framebuffer::WIDTH || h as usize > Framebuffer::HEIGHT {
        return Err(media(format!(
            "image is {w}x{h}; the maximum is {}x{}",
            Framebuffer::WIDTH,
            Framebuffer::HEIGHT
        )));
    }
    Ok(())
}

fn check_frame_count(n: usize) -> Result<(), PlatformError> {
    if n >= MAX_FRAMES {
        return Err(media(format!("too many frames (limit {MAX_FRAMES})")));
    }
    Ok(())
}

/// Straight-alpha RGBA canvas of the image's own size.
struct Canvas {
    w: usize,
    h: usize,
    px: Vec<u8>,
}

impl Canvas {
    fn new(w: usize, h: usize) -> Self {
        Self { w, h, px: vec![0; w * h * 4] }
    }

    /// Clear a rectangle (clipped to the canvas) to transparent.
    fn clear_rect(&mut self, x: usize, y: usize, w: usize, h: usize) {
        for row in y..(y + h).min(self.h) {
            let a = (row * self.w + x.min(self.w)) * 4;
            let b = (row * self.w + (x + w).min(self.w)) * 4;
            self.px[a..b].fill(0);
        }
    }

    /// Draw `src` (RGBA, `w`x`h`) at (x, y), clipped. `over` blends by alpha;
    /// otherwise pixels replace the destination.
    fn draw(&mut self, src: &[u8], x: usize, y: usize, w: usize, h: usize, over: bool) {
        for sy in 0..h {
            let dy = y + sy;
            if dy >= self.h {
                break;
            }
            for sx in 0..w {
                let dx = x + sx;
                if dx >= self.w {
                    break;
                }
                let s = &src[(sy * w + sx) * 4..][..4];
                let d = &mut self.px[(dy * self.w + dx) * 4..][..4];
                if !over {
                    d.copy_from_slice(s);
                } else if s[3] == 255 {
                    d.copy_from_slice(s);
                } else if s[3] != 0 {
                    blend_over(d, s);
                }
            }
        }
    }

    fn render(&self, out: Output) -> Vec<u8> {
        match out {
            Output::Frame => self.to_frame(),
            Output::Native => {
                let mut v = self.px.clone();
                v.chunks_exact_mut(4).for_each(|p| p.swap(0, 2)); // RGBA -> BGRA
                v
            }
        }
    }

    /// Center on a NEXUS frame, compositing onto the background color.
    fn to_frame(&self) -> Vec<u8> {
        let Rgb(br, bg, bb) = BACKGROUND;
        let mut out = vec![0u8; NEXUS_FRAME_BYTES];
        for px in out.chunks_exact_mut(4) {
            px.copy_from_slice(&[bb, bg, br, 0xFF]);
        }
        let ox = (Framebuffer::WIDTH - self.w) / 2;
        let oy = (Framebuffer::HEIGHT - self.h) / 2;
        for y in 0..self.h {
            for x in 0..self.w {
                let s = &self.px[(y * self.w + x) * 4..][..4];
                let a = s[3] as u32;
                let o = ((y + oy) * Framebuffer::WIDTH + x + ox) * 4;
                let mix = |c: u8, bgc: u8| ((c as u32 * a + bgc as u32 * (255 - a) + 127) / 255) as u8;
                out[o] = mix(s[2], bb);
                out[o + 1] = mix(s[1], bg);
                out[o + 2] = mix(s[0], br);
            }
        }
        out
    }
}

/// Straight-alpha "source over destination", in place on `d`.
fn blend_over(d: &mut [u8], s: &[u8]) {
    let sa = s[3] as u32;
    let da = d[3] as u32;
    let oa = sa * 255 + da * (255 - sa); // scaled by 255
    if oa == 0 {
        d.copy_from_slice(&[0, 0, 0, 0]);
        return;
    }
    for i in 0..3 {
        let c = (s[i] as u32 * sa * 255 + d[i] as u32 * da * (255 - sa)) / oa;
        d[i] = c.min(255) as u8;
    }
    d[3] = ((oa + 127) / 255).min(255) as u8;
}

// ---------------------------------------------------------------------------
// GIF

fn gif_err(e: gif::DecodingError) -> PlatformError {
    media(format!("GIF decode error: {e}"))
}

fn decode_gif(data: &[u8], out: Output) -> Result<Animation, PlatformError> {
    let mut opts = gif::DecodeOptions::new();
    opts.set_color_output(gif::ColorOutput::RGBA);
    let mut dec = opts.read_info(Cursor::new(data)).map_err(gif_err)?;
    let (w, h) = (dec.width() as u32, dec.height() as u32);
    check_size(w, h)?;
    let mut canvas = Canvas::new(w as usize, h as usize);
    let mut frames = Vec::new();

    while let Some(f) = dec.read_next_frame().map_err(gif_err)? {
        check_frame_count(frames.len())?;
        let (fx, fy, fw, fh) = (f.left as usize, f.top as usize, f.width as usize, f.height as usize);
        let before = (f.dispose == gif::DisposalMethod::Previous).then(|| canvas.px.clone());

        // GIF transparency is all-or-nothing, so "over" just skips alpha 0.
        canvas.draw(&f.buffer, fx, fy, fw, fh, true);

        // 0 and 1 centiseconds are treated as "unspecified" by browsers.
        let delay = if f.delay < 2 { DEFAULT_DELAY } else { Duration::from_millis(f.delay as u64 * 10) };
        frames.push(Frame { bgra: canvas.render(out), delay });

        match f.dispose {
            gif::DisposalMethod::Background => canvas.clear_rect(fx, fy, fw, fh),
            gif::DisposalMethod::Previous => canvas.px = before.unwrap(),
            _ => {}
        }
    }
    Ok(Animation { frames, native: None }.sized(out, w as usize, h as usize))
}

// ---------------------------------------------------------------------------
// PNG / APNG

fn png_err(e: png::DecodingError) -> PlatformError {
    media(format!("PNG decode error: {e}"))
}

/// Expand decoded 8-bit samples of any color type to RGBA.
fn png_to_rgba(buf: &[u8], color: png::ColorType, pixels: usize) -> Result<Vec<u8>, PlatformError> {
    let mut out = Vec::with_capacity(pixels * 4);
    match color {
        png::ColorType::Rgba => out.extend_from_slice(&buf[..pixels * 4]),
        png::ColorType::Rgb => buf[..pixels * 3].chunks_exact(3).for_each(|p| out.extend_from_slice(&[p[0], p[1], p[2], 255])),
        png::ColorType::Grayscale => buf[..pixels].iter().for_each(|&g| out.extend_from_slice(&[g, g, g, 255])),
        png::ColorType::GrayscaleAlpha => buf[..pixels * 2].chunks_exact(2).for_each(|p| out.extend_from_slice(&[p[0], p[0], p[0], p[1]])),
        png::ColorType::Indexed => return Err(media("unexpanded indexed PNG")),
    }
    Ok(out)
}

fn decode_png(data: &[u8], out: Output) -> Result<Animation, PlatformError> {
    let mut dec = png::Decoder::new(Cursor::new(data));
    dec.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = dec.read_info().map_err(png_err)?;
    let (w, h) = reader.info().size();
    check_size(w, h)?;

    let (color, _) = reader.output_color_type();
    let mut buf = vec![0u8; reader.output_buffer_size().ok_or_else(|| media("PNG too large"))?];
    let mut canvas = Canvas::new(w as usize, h as usize);

    let Some(num_frames) = reader.info().animation_control().map(|a| a.num_frames) else {
        // Plain PNG: one still frame.
        reader.next_frame(&mut buf).map_err(png_err)?;
        let rgba = png_to_rgba(&buf, color, (w * h) as usize)?;
        canvas.draw(&rgba, 0, 0, w as usize, h as usize, false);
        return Ok(Animation::still(canvas.render(out)).sized(out, w as usize, h as usize));
    };

    let mut frames = Vec::new();
    // The default image may or may not be part of the animation; frames
    // without a frame-control chunk are not, and are skipped.
    for _ in 0..=num_frames {
        if frames.len() as u32 >= num_frames {
            break;
        }
        let info = match reader.next_frame(&mut buf) {
            Ok(o) => o,
            Err(png::DecodingError::Parameter(_)) => break, // no more frames
            Err(e) => return Err(png_err(e)),
        };
        let Some(fc) = reader.info().frame_control().copied() else { continue };
        check_frame_count(frames.len())?;

        let (fw, fh) = (fc.width as usize, fc.height as usize);
        let rgba = png_to_rgba(&buf[..info.buffer_size()], color, fw * fh)?;
        let before = (fc.dispose_op == png::DisposeOp::Previous).then(|| canvas.px.clone());
        let (fx, fy) = (fc.x_offset as usize, fc.y_offset as usize);
        canvas.draw(&rgba, fx, fy, fw, fh, fc.blend_op == png::BlendOp::Over);

        let den = if fc.delay_den == 0 { 100 } else { fc.delay_den as u64 };
        let ms = fc.delay_num as u64 * 1000 / den;
        let delay = if ms == 0 { DEFAULT_DELAY } else { Duration::from_millis(ms) };
        frames.push(Frame { bgra: canvas.render(out), delay });

        match fc.dispose_op {
            png::DisposeOp::Background => canvas.clear_rect(fx, fy, fw, fh),
            png::DisposeOp::Previous => canvas.px = before.unwrap(),
            png::DisposeOp::None => {}
        }
    }
    Ok(Animation { frames, native: None }.sized(out, w as usize, h as usize))
}

// ---------------------------------------------------------------------------
// WebP

fn webp_err(e: image_webp::DecodingError) -> PlatformError {
    media(format!("WebP decode error: {e}"))
}

fn decode_webp(data: &[u8], out: Output) -> Result<Animation, PlatformError> {
    let mut dec = image_webp::WebPDecoder::new(Cursor::new(data)).map_err(webp_err)?;
    let (w, h) = dec.dimensions();
    check_size(w, h)?;
    let (w, h) = (w as usize, h as usize);
    let alpha = dec.has_alpha();
    let mut buf = vec![0u8; dec.output_buffer_size().ok_or_else(|| media("WebP too large"))?];

    let to_canvas = |buf: &[u8]| {
        let mut c = Canvas::new(w, h);
        let rgba: Vec<u8> = if alpha {
            buf.to_vec()
        } else {
            buf.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect()
        };
        c.draw(&rgba, 0, 0, w, h, false);
        c
    };

    if !dec.is_animated() {
        dec.read_image(&mut buf).map_err(webp_err)?;
        return Ok(Animation::still(to_canvas(&buf).render(out)).sized(out, w, h));
    }

    // `read_frame` returns the fully composited canvas for each frame.
    let mut frames = Vec::new();
    for _ in 0..dec.num_frames() {
        check_frame_count(frames.len())?;
        let ms = dec.read_frame(&mut buf).map_err(webp_err)?;
        let delay = if ms == 0 { DEFAULT_DELAY } else { Duration::from_millis(ms as u64) };
        frames.push(Frame { bgra: to_canvas(&buf).render(out), delay });
    }
    Ok(Animation { frames, native: None }.sized(out, w, h))
}

#[cfg(test)]
mod tests;
