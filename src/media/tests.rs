use super::*;
use std::time::Duration;

const RED: [u8; 4] = [255, 0, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];

/// (r, g, b) at a NEXUS pixel.
fn px(f: &Frame, x: usize, y: usize) -> (u8, u8, u8) {
    let i = (y * Framebuffer::WIDTH + x) * 4;
    (f.bgra[i + 2], f.bgra[i + 1], f.bgra[i])
}

fn rgba(n: usize, c: [u8; 4]) -> Vec<u8> {
    c.iter().copied().cycle().take(n * 4).collect()
}

fn is_media_err(r: Result<Animation, PlatformError>, needle: &str) -> bool {
    matches!(r, Err(PlatformError::Media(m)) if m.contains(needle))
}

// 2x1 images are centered at x = 319..321, y = 23.
const X0: usize = 319;
const Y0: usize = 23;

// ---- GIF ------------------------------------------------------------------

fn gif_frame(w: u16, h: u16, pixels: &[u8], delay: u16, dispose: gif::DisposalMethod) -> gif::Frame<'static> {
    let mut p = pixels.to_vec();
    let mut f = gif::Frame::from_rgba(w, h, &mut p);
    f.delay = delay;
    f.dispose = dispose;
    f
}

fn gif_bytes(w: u16, h: u16, frames: &[gif::Frame<'_>]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut enc = gif::Encoder::new(&mut out, w, h, &[]).unwrap();
        enc.set_repeat(gif::Repeat::Infinite).unwrap();
        for f in frames {
            enc.write_frame(f).unwrap();
        }
    }
    out
}

#[test]
fn gif_frames_delays_and_centering() {
    let a = gif_frame(2, 1, &rgba(2, RED), 5, gif::DisposalMethod::Keep);
    let b = gif_frame(2, 1, &rgba(2, BLUE), 0, gif::DisposalMethod::Keep);
    let anim = decode(&gif_bytes(2, 1, &[a, b])).unwrap();

    assert_eq!(anim.frames.len(), 2);
    assert!(anim.is_animated());
    assert_eq!(anim.frames[0].delay, Duration::from_millis(50));
    assert_eq!(anim.frames[1].delay, Duration::from_millis(100), "0 cs means unspecified");
    for f in &anim.frames {
        assert_eq!(f.bgra.len(), NEXUS_FRAME_BYTES);
    }
    assert_eq!(px(&anim.frames[0], X0, Y0), (255, 0, 0));
    assert_eq!(px(&anim.frames[0], X0 + 1, Y0), (255, 0, 0));
    assert_eq!(px(&anim.frames[1], X0, Y0), (0, 0, 255));
    // Outside the image: black, opaque.
    assert_eq!(px(&anim.frames[0], 0, 0), (0, 0, 0));
    assert_eq!(px(&anim.frames[0], X0 - 1, Y0), (0, 0, 0));
    assert_eq!(px(&anim.frames[0], X0, Y0 + 1), (0, 0, 0));
    assert_eq!(anim.frames[0].bgra[3], 255);
}

#[test]
fn gif_transparent_pixels_keep_previous() {
    let mut second = rgba(2, BLUE);
    second[..4].copy_from_slice(&[0, 0, 0, 0]); // pixel 0 transparent
    let a = gif_frame(2, 1, &rgba(2, RED), 10, gif::DisposalMethod::Keep);
    let b = gif_frame(2, 1, &second, 10, gif::DisposalMethod::Keep);
    let anim = decode(&gif_bytes(2, 1, &[a, b])).unwrap();
    assert_eq!(px(&anim.frames[1], X0, Y0), (255, 0, 0), "transparent: previous shows through");
    assert_eq!(px(&anim.frames[1], X0 + 1, Y0), (0, 0, 255));
}

#[test]
fn gif_dispose_background_clears() {
    let a = gif_frame(2, 1, &rgba(2, RED), 10, gif::DisposalMethod::Background);
    let b = gif_frame(1, 1, &rgba(1, BLUE), 10, gif::DisposalMethod::Keep);
    let anim = decode(&gif_bytes(2, 1, &[a, b])).unwrap();
    assert_eq!(px(&anim.frames[0], X0 + 1, Y0), (255, 0, 0));
    assert_eq!(px(&anim.frames[1], X0, Y0), (0, 0, 255));
    assert_eq!(px(&anim.frames[1], X0 + 1, Y0), (0, 0, 0), "cleared by disposal");
}

#[test]
fn gif_dispose_previous_restores() {
    let a = gif_frame(2, 1, &rgba(2, RED), 10, gif::DisposalMethod::Keep);
    let b = gif_frame(1, 1, &rgba(1, BLUE), 10, gif::DisposalMethod::Previous);
    let c = gif_frame(1, 1, &rgba(1, [0, 255, 0, 255]), 10, gif::DisposalMethod::Keep);
    let mut c = c;
    c.left = 1;
    let anim = decode(&gif_bytes(2, 1, &[a, b, c])).unwrap();
    assert_eq!(px(&anim.frames[1], X0, Y0), (0, 0, 255));
    // After frame b is disposed, pixel 0 is red again; frame c draws pixel 1.
    assert_eq!(px(&anim.frames[2], X0, Y0), (255, 0, 0));
    assert_eq!(px(&anim.frames[2], X0 + 1, Y0), (0, 255, 0));
}

#[test]
fn gif_size_limits() {
    let ok = gif_frame(640, 48, &rgba(640 * 48, RED), 5, gif::DisposalMethod::Keep);
    let anim = decode(&gif_bytes(640, 48, &[ok])).unwrap();
    assert_eq!(px(&anim.frames[0], 0, 0), (255, 0, 0));
    assert_eq!(px(&anim.frames[0], 639, 47), (255, 0, 0));

    let wide = gif_frame(641, 1, &rgba(641, RED), 5, gif::DisposalMethod::Keep);
    assert!(is_media_err(decode(&gif_bytes(641, 1, &[wide])), "641x1"));
    let tall = gif_frame(1, 49, &rgba(49, RED), 5, gif::DisposalMethod::Keep);
    assert!(is_media_err(decode(&gif_bytes(1, 49, &[tall])), "1x49"));
}

// ---- PNG / APNG -----------------------------------------------------------

fn png_still(w: u32, h: u32, pixels: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().unwrap().write_image_data(pixels).unwrap();
    out
}

#[test]
fn png_still_image() {
    let anim = decode(&png_still(2, 1, &[RED, BLUE].concat())).unwrap();
    assert_eq!(anim.frames.len(), 1);
    assert!(!anim.is_animated());
    assert_eq!(px(&anim.frames[0], X0, Y0), (255, 0, 0));
    assert_eq!(px(&anim.frames[0], X0 + 1, Y0), (0, 0, 255));
}

#[test]
fn png_half_transparent_over_black() {
    let anim = decode(&png_still(1, 1, &[200, 100, 50, 128])).unwrap();
    let (r, g, b) = px(&anim.frames[0], 319, Y0);
    // ~half intensity on black (alpha 128/255).
    assert!((98..=102).contains(&r) && (49..=51).contains(&g) && (24..=26).contains(&b), "{r},{g},{b}");
}

#[test]
fn png_size_limits() {
    assert!(is_media_err(decode(&png_still(641, 1, &rgba(641, RED))), "641x1"));
    assert!(is_media_err(decode(&png_still(1, 49, &rgba(49, RED))), "1x49"));
    assert!(decode(&png_still(640, 48, &rgba(640 * 48, RED))).is_ok());
}

fn apng(sep_default: bool, dispose_first: png::DisposeOp) -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, 2, 1);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_animated(2, 0).unwrap();
    if sep_default {
        enc.set_sep_def_img(true).unwrap();
    }
    let mut w = enc.write_header().unwrap();
    if sep_default {
        w.write_image_data(&rgba(2, [9, 9, 9, 255])).unwrap(); // default image, not animated
    }
    w.set_frame_delay(1, 10).unwrap();
    w.set_dispose_op(dispose_first).unwrap();
    w.write_image_data(&rgba(2, RED)).unwrap();
    w.set_dispose_op(png::DisposeOp::None).unwrap();
    w.set_frame_delay(3, 10).unwrap();
    w.set_frame_dimension(1, 1).unwrap();
    w.set_frame_position(0, 0).unwrap();
    w.write_image_data(&BLUE).unwrap();
    w.finish().unwrap();
    out
}

#[test]
fn apng_frames_and_delays() {
    let anim = decode(&apng(false, png::DisposeOp::None)).unwrap();
    assert_eq!(anim.frames.len(), 2);
    assert_eq!(anim.frames[0].delay, Duration::from_millis(100));
    assert_eq!(anim.frames[1].delay, Duration::from_millis(300));
    assert_eq!(px(&anim.frames[0], X0, Y0), (255, 0, 0));
    // Second frame is a 1x1 patch over the first.
    assert_eq!(px(&anim.frames[1], X0, Y0), (0, 0, 255));
    assert_eq!(px(&anim.frames[1], X0 + 1, Y0), (255, 0, 0));
}

#[test]
fn apng_dispose_background() {
    let anim = decode(&apng(false, png::DisposeOp::Background)).unwrap();
    assert_eq!(anim.frames.len(), 2);
    assert_eq!(px(&anim.frames[1], X0, Y0), (0, 0, 255));
    assert_eq!(px(&anim.frames[1], X0 + 1, Y0), (0, 0, 0), "first frame area cleared");
}

#[test]
fn apng_separate_default_image_is_skipped() {
    let anim = decode(&apng(true, png::DisposeOp::None)).unwrap();
    assert_eq!(anim.frames.len(), 2);
    assert_eq!(px(&anim.frames[0], X0, Y0), (255, 0, 0), "default image (gray) is not a frame");
}

// ---- WebP -----------------------------------------------------------------

fn webp_still(w: u32, h: u32, pixels: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    image_webp::WebPEncoder::new(&mut out).encode(pixels, w, h, image_webp::ColorType::Rgba8).unwrap();
    out
}

/// The `VP8L` chunk (header included) of a still lossless WebP.
fn vp8l_chunk(webp: &[u8]) -> Vec<u8> {
    let mut i = 12;
    while i + 8 <= webp.len() {
        let size = u32::from_le_bytes(webp[i + 4..i + 8].try_into().unwrap()) as usize;
        let end = i + 8 + size + (size & 1);
        if &webp[i..i + 4] == b"VP8L" {
            return webp[i..end.min(webp.len())].to_vec();
        }
        i = end;
    }
    panic!("no VP8L chunk");
}

fn chunk(tag: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut c = tag.to_vec();
    c.extend((body.len() as u32).to_le_bytes());
    c.extend(body);
    if body.len() & 1 == 1 {
        c.push(0);
    }
    c
}

fn u24(v: u32) -> [u8; 3] {
    [v as u8, (v >> 8) as u8, (v >> 16) as u8]
}

/// Hand-assembled animated WebP (the encoder only writes stills): each
/// `(w, h, color, ms)` becomes a full-canvas lossless frame.
fn webp_animated(w: u32, h: u32, frames: &[(u32, u32, [u8; 4], u32)]) -> Vec<u8> {
    let mut vp8x = vec![0x12, 0, 0, 0]; // animation + alpha
    vp8x.extend(u24(w - 1));
    vp8x.extend(u24(h - 1));
    let mut body = b"WEBP".to_vec();
    body.extend(chunk(b"VP8X", &vp8x));
    body.extend(chunk(b"ANIM", &[0, 0, 0, 0, 0, 0]));
    for &(fw, fh, color, ms) in frames {
        let img = vp8l_chunk(&webp_still(fw, fh, &rgba((fw * fh) as usize, color)));
        let mut anmf = Vec::new();
        anmf.extend(u24(0));
        anmf.extend(u24(0));
        anmf.extend(u24(fw - 1));
        anmf.extend(u24(fh - 1));
        anmf.extend(u24(ms));
        anmf.push(0b10); // blend = no, dispose = none
        anmf.extend(img);
        body.extend(chunk(b"ANMF", &anmf));
    }
    let mut out = b"RIFF".to_vec();
    out.extend((body.len() as u32).to_le_bytes());
    out.extend(body);
    out
}

#[test]
fn webp_still_image() {
    let anim = decode(&webp_still(2, 1, &[RED, BLUE].concat())).unwrap();
    assert_eq!(anim.frames.len(), 1);
    assert_eq!(px(&anim.frames[0], X0, Y0), (255, 0, 0));
    assert_eq!(px(&anim.frames[0], X0 + 1, Y0), (0, 0, 255));
}

#[test]
fn webp_animated_frames_and_delays() {
    let anim = decode(&webp_animated(2, 1, &[(2, 1, RED, 40), (2, 1, BLUE, 70)])).unwrap();
    assert_eq!(anim.frames.len(), 2);
    assert_eq!(anim.frames[0].delay, Duration::from_millis(40));
    assert_eq!(anim.frames[1].delay, Duration::from_millis(70));
    assert_eq!(px(&anim.frames[0], X0, Y0), (255, 0, 0));
    assert_eq!(px(&anim.frames[1], X0, Y0), (0, 0, 255));
}

#[test]
fn webp_size_limits() {
    assert!(is_media_err(decode(&webp_still(641, 1, &rgba(641, RED))), "641x1"));
    assert!(is_media_err(decode(&webp_still(1, 49, &rgba(49, RED))), "1x49"));
    assert!(is_media_err(decode(&webp_animated(641, 1, &[(641, 1, RED, 40)])), "641x1"));
}

// ---- General --------------------------------------------------------------

#[test]
fn unknown_format_rejected() {
    assert!(is_media_err(decode(b"definitely not an image"), "unrecognized"));
    assert!(is_media_err(decode(b""), "unrecognized"));
}

#[test]
fn truncated_file_is_an_error_not_a_panic() {
    let full = gif_bytes(2, 1, &[gif_frame(2, 1, &rgba(2, RED), 5, gif::DisposalMethod::Keep)]);
    assert!(decode(&full[..full.len() / 2]).is_err());
    let full = png_still(2, 1, &rgba(2, RED));
    assert!(decode(&full[..full.len() - 20]).is_err());
}

#[test]
fn blend_over_math() {
    let mut d = [0, 0, 0, 0];
    blend_over(&mut d, &[200, 100, 50, 128]);
    assert_eq!(d[3], 128);
    assert!((199..=200).contains(&d[0]));
    let mut d = [10, 20, 30, 255];
    blend_over(&mut d, &[255, 255, 255, 0]);
    assert_eq!(d, [10, 20, 30, 255]);
}

#[test]
fn overlay_is_applied_to_every_frame() {
    let a = gif_frame(2, 1, &rgba(2, RED), 5, gif::DisposalMethod::Keep);
    let b = gif_frame(2, 1, &rgba(2, BLUE), 5, gif::DisposalMethod::Keep);
    let mut anim = decode(&gif_bytes(2, 1, &[a, b])).unwrap();

    // Opaque white pixel at (X0, Y0) and a 50% one at (X0 + 1, Y0), premultiplied BGRA.
    let mut layer = crate::text::TextLayer::transparent();
    let i = (Y0 * Framebuffer::WIDTH + X0) * 4;
    layer.data_mut()[i..i + 4].copy_from_slice(&[255, 255, 255, 255]);
    layer.data_mut()[i + 4..i + 8].copy_from_slice(&[128, 128, 128, 128]);
    anim.overlay(&layer);

    for f in &anim.frames {
        assert_eq!(px(f, X0, Y0), (255, 255, 255));
        assert_eq!(f.bgra[3], 255);
        assert_eq!(px(f, 0, 0), (0, 0, 0), "untouched elsewhere");
    }
    // Under the 50% pixel the underlying frame still shows through.
    let (r0, _, b0) = px(&anim.frames[0], X0 + 1, Y0);
    let (r1, _, b1) = px(&anim.frames[1], X0 + 1, Y0);
    assert!(r0 > b0, "red frame stays reddish");
    assert!(b1 > r1, "blue frame stays bluish");
}
