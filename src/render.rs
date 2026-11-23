//! Draws a screen's static appearance into a 640x48 BGRA frame: background,
//! then each section left to right.
//!
//! Everything here is pure drawing (no device, no clock), so it can be
//! checked off-device. Data sections show made-up sample values until real
//! sampling exists, and animated images show their first frame.

use nexus_rs::screen::{NEXUS_FRAME_BYTES, NEXUS_HEIGHT, NEXUS_WIDTH};

use crate::config::{Button, ButtonStyle, Data, General, Kind, Screen, Section, TextSpec, Visual};
use crate::error::PlatformError;
use crate::framebuffer::{Rect, Rgb};
use crate::media::{self, Sprite};
use crate::text::{TextRasterizer, TextStyle};

const GREY: Rgb = Rgb(192, 192, 192);
const LIGHT: Rgb = Rgb(223, 223, 223);
const DARK: Rgb = Rgb(128, 128, 128);
const WHITE: Rgb = Rgb(255, 255, 255);
const BLACK: Rgb = Rgb(0, 0, 0);
/// Gap between a button face and its section edge.
const BUTTON_MARGIN: usize = 3;

/// The rectangle of each section, left to right, full height.
pub fn layout(screen: &Screen) -> Vec<Rect> {
    let mut x = 0;
    screen
        .sections
        .iter()
        .map(|s| {
            let r = Rect { x, y: 0, w: s.width as usize, h: NEXUS_HEIGHT };
            x += r.w;
            r
        })
        .collect()
}

/// The frame every screen starts from: the first frame of
/// `general.background`, or black.
pub fn background(general: &General) -> Result<Vec<u8>, PlatformError> {
    match &general.background {
        Some(path) => Ok(media::load(path)?.frames.swap_remove(0).bgra),
        None => Ok(black()),
    }
}

fn black() -> Vec<u8> {
    [0, 0, 0, 255].repeat(NEXUS_FRAME_BYTES / 4)
}

/// Render one screen over `background`.
pub fn render_screen(
    screen: &Screen,
    background: &[u8],
    text: &mut dyn TextRasterizer,
) -> Result<Vec<u8>, PlatformError> {
    let mut frame = background.to_vec();
    for (section, rect) in screen.sections.iter().zip(layout(screen)) {
        render_section(&mut Ctx { frame: &mut frame, text }, section, rect, false)
            .map_err(|e| with_context(e, &screen.name, &section.name))?;
    }
    Ok(frame)
}

fn with_context(e: PlatformError, screen: &str, section: &str) -> PlatformError {
    match e {
        PlatformError::Media(m) => PlatformError::Media(format!("screen '{screen}', section '{section}': {m}")),
        PlatformError::Font(m) => PlatformError::Font(format!("screen '{screen}', section '{section}': {m}")),
        other => other,
    }
}

struct Ctx<'a> {
    frame: &'a mut [u8],
    text: &'a mut dyn TextRasterizer,
}

/// One section drawn over `background`, as just its rectangle (BGRA,
/// `rect.w` x 48, row-major). With `pressed`, a button is drawn held down.
pub fn render_region(
    section: &Section,
    rect: Rect,
    background: &[u8],
    text: &mut dyn TextRasterizer,
    pressed: bool,
) -> Result<Vec<u8>, PlatformError> {
    let mut frame = background.to_vec();
    render_section(&mut Ctx { frame: &mut frame, text }, section, rect, pressed)?;
    let mut out = Vec::with_capacity(rect.w * NEXUS_HEIGHT * 4);
    for y in 0..NEXUS_HEIGHT {
        out.extend_from_slice(&frame[(y * NEXUS_WIDTH + rect.x) * 4..][..rect.w * 4]);
    }
    Ok(out)
}

fn render_section(c: &mut Ctx, section: &Section, rect: Rect, pressed: bool) -> Result<(), PlatformError> {
    match &section.kind {
        Kind::Image { path } => {
            let sprite = media::load_sprite(path)?;
            c.blit(&sprite, rect);
        }
        Kind::Button(b) => draw_button(c, b, &section.name, rect, pressed)?,
        Kind::TextLabel { text, style } => c.text(text, rect, style, WHITE)?,
        Kind::Data(d) => draw_data(c, d, &section.name, rect)?,
        Kind::Graph { .. } => {
            // Placeholder: an outlined box so the reserved space is visible.
            c.outline(rect.inset(1), Rgb(96, 96, 96));
            let small = TextSpec { size: Some(14), ..TextSpec::default() };
            c.text("graph (placeholder)", rect.inset(3), &small, Rgb(160, 160, 160))?;
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ drawing

impl Ctx<'_> {
    fn set(&mut self, x: usize, y: usize, Rgb(r, g, b): Rgb) {
        if x < NEXUS_WIDTH && y < NEXUS_HEIGHT {
            let i = (y * NEXUS_WIDTH + x) * 4;
            self.frame[i..i + 4].copy_from_slice(&[b, g, r, 255]);
        }
    }

    fn fill(&mut self, r: Rect, c: Rgb) {
        for y in r.y..r.y + r.h {
            for x in r.x..r.x + r.w {
                self.set(x, y, c);
            }
        }
    }

    fn outline(&mut self, r: Rect, c: Rgb) {
        self.bevel(r, c, c);
    }

    /// 1 px frame: top and left edges in `tl`, bottom and right in `br`.
    fn bevel(&mut self, r: Rect, tl: Rgb, br: Rgb) {
        if r.w == 0 || r.h == 0 {
            return;
        }
        for x in r.x..r.x + r.w {
            self.set(x, r.y, tl);
            self.set(x, r.y + r.h - 1, br);
        }
        for y in r.y..r.y + r.h {
            self.set(r.x, y, tl);
            self.set(r.x + r.w - 1, y, br);
        }
    }

    /// A rounded box. `fill` gives the color for a row (`None` leaves what
    /// is underneath); `border` is a 1 px outline.
    fn rounded(&mut self, r: Rect, radius: i64, border: Option<Rgb>, fill: &dyn Fn(usize) -> Option<Rgb>) {
        for y in r.y..r.y + r.h {
            for x in r.x..r.x + r.w {
                let (xi, yi) = (x as i64, y as i64);
                if !inside(xi, yi, r, radius) {
                    continue;
                }
                let edge = !inside(xi, yi, r.inset(1), (radius - 1).max(0));
                match (edge, border) {
                    (true, Some(b)) => self.set(x, y, b),
                    _ => {
                        if let Some(c) = fill(y - r.y) {
                            self.set(x, y, c);
                        }
                    }
                }
            }
        }
    }

    /// Darken the pixels of `r` by `amount` (0..=1).
    fn darken(&mut self, r: Rect, amount: f32) {
        for y in r.y..(r.y + r.h).min(NEXUS_HEIGHT) {
            for x in r.x..(r.x + r.w).min(NEXUS_WIDTH) {
                let i = (y * NEXUS_WIDTH + x) * 4;
                for k in 0..3 {
                    self.frame[i + k] = (self.frame[i + k] as f32 * (1.0 - amount)).round() as u8;
                }
            }
        }
    }

    /// Draw the first frame of `sprite` centered in `area`, cropping what
    /// does not fit and blending by alpha over what is there.
    fn blit(&mut self, sprite: &Sprite, area: Rect) {
        let src = &sprite.frames[0].bgra;
        let ox = area.x as i64 + (area.w as i64 - sprite.w as i64) / 2;
        let oy = area.y as i64 + (area.h as i64 - sprite.h as i64) / 2;
        for sy in 0..sprite.h {
            for sx in 0..sprite.w {
                let (x, y) = (ox + sx as i64, oy + sy as i64);
                let in_area = x >= area.x as i64
                    && x < (area.x + area.w) as i64
                    && y >= area.y as i64
                    && y < (area.y + area.h) as i64;
                if !in_area {
                    continue;
                }
                let s = &src[(sy * sprite.w + sx) * 4..][..4];
                let a = s[3] as u32;
                let o = (y as usize * NEXUS_WIDTH + x as usize) * 4;
                for i in 0..3 {
                    let d = self.frame[o + i] as u32;
                    self.frame[o + i] = ((s[i] as u32 * a + d * (255 - a) + 127) / 255) as u8;
                }
            }
        }
    }

    /// Text laid out in `rect`. `spec` overrides the defaults (system font,
    /// 30 px, `default_color`).
    fn text(&mut self, text: &str, rect: Rect, spec: &TextSpec, default_color: Rgb) -> Result<(), PlatformError> {
        if rect.w == 0 || rect.h == 0 || text.is_empty() {
            return Ok(());
        }
        let mut style = TextStyle { rect, font: spec.font.clone(), fg: spec.color.unwrap_or(default_color), ..TextStyle::default() };
        if let Some(px) = spec.size {
            style.px_height = px;
        }
        self.text.draw(text, &style)?.composite_onto(self.frame);
        Ok(())
    }
}

/// Is (x, y) inside `r` with corners rounded by `radius`?
fn inside(x: i64, y: i64, r: Rect, radius: i64) -> bool {
    let (x0, y0) = (r.x as i64, r.y as i64);
    let (x1, y1) = ((r.x + r.w) as i64 - 1, (r.y + r.h) as i64 - 1);
    if x < x0 || x > x1 || y < y0 || y > y1 {
        return false;
    }
    let near = |v: i64, lo: i64, hi: i64| {
        if v < lo + radius {
            lo + radius
        } else if v > hi - radius {
            hi - radius
        } else {
            v
        }
    };
    let (cx, cy) = (near(x, x0, x1), near(y, y0, y1));
    (x - cx).pow(2) + (y - cy).pow(2) <= radius * radius
}

fn lerp(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let m = |p: u8, q: u8| (p as f32 + (q as f32 - p as f32) * t).round() as u8;
    Rgb(m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
}

// ------------------------------------------------------------------ buttons

fn draw_button(
    c: &mut Ctx,
    b: &Button,
    section_name: &str,
    section: Rect,
    pressed: bool,
) -> Result<(), PlatformError> {
    let face = section.inset(BUTTON_MARGIN);
    let h = face.h.max(1);
    // Held down: light/dark bevel edges swap, and the caption moves 1 px.
    let bevel = |c: &mut Ctx, r: Rect, tl: Rgb, br: Rgb| if pressed { c.bevel(r, br, tl) } else { c.bevel(r, tl, br) };
    let shade = |col: Rgb| if pressed { lerp(col, BLACK, 0.12) } else { col };
    let rows = move |top: Rgb, bottom: Rgb| move |y: usize| Some(shade(lerp(top, bottom, y as f32 / (h - 1).max(1) as f32)));
    // Faces are light, so captions default to black, except on an image face.
    let mut caption_color = BLACK;
    let mut nudge = pressed;

    match &b.style {
        ButtonStyle::Win30 => {
            c.rounded(face, 1, Some(BLACK), &|_| Some(GREY));
            bevel(c, face.inset(1), WHITE, DARK);
        }
        ButtonStyle::Win31 => {
            c.fill(face, GREY);
            c.outline(face, BLACK);
            bevel(c, face.inset(1), WHITE, DARK);
            bevel(c, face.inset(2), GREY, DARK);
        }
        ButtonStyle::Win95 => {
            c.fill(face, GREY);
            bevel(c, face, WHITE, BLACK);
            bevel(c, face.inset(1), LIGHT, DARK);
        }
        ButtonStyle::Win7 => {
            let half = h / 2;
            let (t0, t1, b0, b1) = if pressed {
                (Rgb(196, 229, 246), Rgb(152, 209, 239), Rgb(110, 176, 219), Rgb(86, 157, 202))
            } else {
                (Rgb(242, 242, 242), Rgb(235, 235, 235), Rgb(221, 221, 221), Rgb(207, 207, 207))
            };
            let fill = move |y: usize| {
                Some(if y < half {
                    lerp(t0, t1, y as f32 / half.max(1) as f32)
                } else {
                    lerp(b0, b1, (y - half) as f32 / (h - half).max(1) as f32)
                })
            };
            let border = if pressed { Rgb(44, 98, 139) } else { Rgb(112, 112, 112) };
            c.rounded(face, 3, Some(border), &fill);
            if !pressed {
                c.rounded(face.inset(1), 2, Some(WHITE), &|_| None);
            }
        }
        ButtonStyle::Macos7 => {
            // System 7 inverts the whole button while it is held.
            let fill = if pressed { BLACK } else { WHITE };
            c.rounded(face, 3, Some(BLACK), &|_| Some(fill));
            if pressed {
                caption_color = WHITE;
                nudge = false;
            }
        }
        ButtonStyle::Macos8 => {
            c.rounded(face, 3, Some(BLACK), &rows(Rgb(238, 238, 238), Rgb(200, 200, 200)));
            bevel(c, face.inset(1), WHITE, Rgb(136, 136, 136));
        }
        ButtonStyle::Image(path) => {
            let sprite = media::load_sprite(path)?;
            c.blit(&sprite, face);
            if pressed {
                c.darken(face, 0.3);
            }
            caption_color = WHITE;
        }
    }

    let mut caption_rect = face.inset(2);
    if nudge {
        caption_rect.x += 1;
        caption_rect.y += 1;
    }
    let caption = b.text.as_deref().unwrap_or(section_name);
    c.text(caption, caption_rect, &b.text_style, caption_color)
}

// --------------------------------------------------------------------- data

/// Stand-in for a real sample: smooth, deterministic, in 0.05..=1.
fn fake_sample(i: usize) -> f32 {
    let t = i as f32;
    (0.55 + 0.30 * (t * 0.9).sin() + 0.12 * (t * 2.3).sin()).clamp(0.05, 1.0)
}

fn draw_data(c: &mut Ctx, d: &Data, section_name: &str, section: Rect) -> Result<(), PlatformError> {
    let area = section.inset(3);
    if area.w == 0 || area.h == 0 {
        return Ok(());
    }
    let bright = Rgb(64, 200, 96);
    let dim = Rgb(28, 90, 44);
    match d.visual {
        Visual::Histogram => {
            const BAR: usize = 4;
            const GAP: usize = 2;
            let n = (area.w + GAP) / (BAR + GAP);
            for i in 0..n {
                let bar_h = ((fake_sample(i) * area.h as f32).round() as usize).clamp(1, area.h);
                c.fill(Rect { x: area.x + i * (BAR + GAP), y: area.y + area.h - bar_h, w: BAR, h: bar_h }, bright);
            }
        }
        Visual::HistogramSmooth => {
            const STEP: usize = 8; // px between samples
            for dx in 0..area.w {
                let (i, f) = (dx / STEP, (dx % STEP) as f32 / STEP as f32);
                let f = (1.0 - (f * std::f32::consts::PI).cos()) / 2.0; // cosine interpolation
                let v = fake_sample(i) * (1.0 - f) + fake_sample(i + 1) * f;
                let col_h = ((v * area.h as f32).round() as usize).clamp(1, area.h);
                let top = area.y + area.h - col_h;
                c.fill(Rect { x: area.x + dx, y: top, w: 1, h: col_h }, dim);
                c.set(area.x + dx, top, bright);
            }
        }
        Visual::Numeric => {
            let value = fake_sample(7) * 100.0;
            c.text(&format!("{value:.1}"), section, &d.text_style, WHITE)?;
        }
        Visual::Text => {
            c.text(&format!("{section_name}: ok"), section, &d.text_style, WHITE)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::text::TextLayer;
    use std::path::Path;

    /// Draws nothing, remembers what it was asked to draw.
    #[derive(Default)]
    struct Recorder(Vec<(String, TextStyle)>);

    impl TextRasterizer for Recorder {
        fn draw(&mut self, text: &str, style: &TextStyle) -> Result<TextLayer, PlatformError> {
            self.0.push((text.to_string(), style.clone()));
            Ok(TextLayer::transparent())
        }
    }

    fn cfg(sections: &str) -> Config {
        Config::parse(&format!("screens:\n  a:\n    sections:\n{sections}"), Path::new(".")).unwrap()
    }

    fn px(frame: &[u8], x: usize, y: usize) -> Rgb {
        let i = (y * NEXUS_WIDTH + x) * 4;
        Rgb(frame[i + 2], frame[i + 1], frame[i])
    }

    fn render(c: &Config, rec: &mut Recorder) -> Vec<u8> {
        render_screen(&c.screens[0], &black(), rec).unwrap()
    }

    #[test]
    fn layout_is_left_to_right() {
        let c = cfg("      - {name: a, width: 100, type: graph}\n      - {name: b, width: 30, type: graph}\n");
        let l = layout(&c.screens[0]);
        assert_eq!((l[0].x, l[0].w), (0, 100));
        assert_eq!((l[1].x, l[1].w, l[1].h), (100, 30, 48));
    }

    #[test]
    fn unused_width_stays_background() {
        let c = cfg("      - {name: a, width: 100, type: button, action: custom, style: win95}\n");
        let mut rec = Recorder::default();
        let bg: Vec<u8> = [10, 20, 30, 255].repeat(NEXUS_FRAME_BYTES / 4);
        let f = render_screen(&c.screens[0], &bg, &mut rec).unwrap();
        assert_eq!(px(&f, 500, 24), Rgb(30, 20, 10));
        assert_eq!(px(&f, 50, 24), GREY); // inside the face
        assert_eq!(px(&f, 1, 1), Rgb(30, 20, 10)); // button margin shows the background
    }

    #[test]
    fn win95_bevel_colors() {
        let c = cfg("      - {name: a, width: 100, type: button, action: custom, style: win95}\n");
        let f = render(&c, &mut Recorder::default());
        assert_eq!(px(&f, 3, 20), WHITE); // left edge
        assert_eq!(px(&f, 4, 20), LIGHT);
        assert_eq!(px(&f, 96, 20), BLACK); // right edge (face is x 3..=96)
        assert_eq!(px(&f, 95, 20), DARK);
    }

    #[test]
    fn every_style_draws_a_face() {
        for style in ["win30", "win31", "win95", "win7", "macos7", "macos8"] {
            let c = cfg(&format!("      - {{name: a, width: 100, type: button, action: custom, style: {style}}}\n"));
            let f = render(&c, &mut Recorder::default());
            assert_ne!(px(&f, 50, 24), BLACK, "{style}");
            assert_ne!(px(&f, 10, 10), BLACK, "{style}");
        }
    }

    #[test]
    fn caption_defaults_and_overrides() {
        let c = cfg(
            "      - {name: plain, width: 100, type: button, action: custom}\n\
             \x20     - {name: styled, width: 100, type: button, action: custom, text: Hi, font: Consolas, size: 20, color: '#ff0000'}\n\
             \x20     - {name: lbl, width: 100, type: textlabel, text: yo}\n",
        );
        let mut rec = Recorder::default();
        render(&c, &mut rec);
        let (t0, s0) = &rec.0[0];
        assert_eq!((t0.as_str(), s0.px_height, s0.fg), ("plain", 30, BLACK)); // caption falls back to the name
        assert_eq!(s0.rect, Rect { x: 5, y: 5, w: 90, h: 38 });
        assert!(s0.font.is_none());
        let (t1, s1) = &rec.0[1];
        assert_eq!((t1.as_str(), s1.px_height, s1.fg, s1.font.as_deref()), ("Hi", 20, Rgb(255, 0, 0), Some("Consolas")));
        let (t2, s2) = &rec.0[2];
        assert_eq!((t2.as_str(), s2.px_height, s2.fg), ("yo", 30, WHITE));
        assert_eq!(s2.rect, Rect { x: 200, y: 0, w: 100, h: 48 });
    }

    #[test]
    fn data_visuals_draw_inside_their_section_only() {
        for v in ["histogram", "histogram-smooth"] {
            let c = cfg(&format!(
                "      - {{name: a, width: 50, type: graph}}\n      - {{name: d, width: 200, type: data, visual: {v}}}\n"
            ));
            let f = render(&c, &mut Recorder::default());
            let lit = |x0: usize, x1: usize| (x0..x1).any(|x| (0..48).any(|y| px(&f, x, y) != BLACK));
            assert!(lit(50, 250), "{v} drew nothing");
            assert!(!lit(250, 640), "{v} leaked past its section");
            assert_eq!(px(&f, 51, 0), BLACK, "{v}: inset keeps the top-left clear");
        }
    }

    #[test]
    fn numeric_and_text_visuals_ask_for_text() {
        let c = cfg(
            "      - {name: n, width: 100, type: data, visual: numeric}\n\
             \x20     - {name: t, width: 100, type: data, visual: text}\n",
        );
        let mut rec = Recorder::default();
        render(&c, &mut rec);
        assert_eq!(rec.0.len(), 2);
        assert!(rec.0[0].0.parse::<f32>().is_ok(), "{}", rec.0[0].0);
        assert_eq!(rec.0[1].0, "t: ok");
    }

    #[test]
    fn rounded_corners_are_cut() {
        let r = Rect { x: 0, y: 0, w: 20, h: 20 };
        assert!(!inside(0, 0, r, 3));
        assert!(inside(3, 0, r, 3));
        assert!(inside(10, 10, r, 3));
        assert!(!inside(20, 5, r, 3));
        assert!(inside(0, 0, r, 0));
    }

    #[test]
    fn image_section_keeps_alpha_and_crops() {
        let dir = std::env::temp_dir().join(format!("nexus-render-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.png");
        // 4x2 RGBA: left half opaque red, right half fully transparent.
        let mut data = Vec::new();
        for _ in 0..2 {
            data.extend_from_slice(&[255, 0, 0, 255, 255, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0]);
        }
        let mut enc = png::Encoder::new(std::fs::File::create(&path).unwrap(), 4, 2);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().unwrap().write_image_data(&data).unwrap();

        let c = cfg(&format!("      - {{name: p, width: 10, type: image, path: '{}'}}\n", path.display()));
        let bg: Vec<u8> = [255, 0, 0, 255].repeat(NEXUS_FRAME_BYTES / 4); // blue
        let f = render_screen(&c.screens[0], &bg, &mut Recorder::default()).unwrap();
        // Centered in a 10x48 section: image x 3..7, y 23..25.
        assert_eq!(px(&f, 3, 23), Rgb(255, 0, 0));
        assert_eq!(px(&f, 5, 23), px(&bg, 5, 23)); // transparent: background shows through
        assert_eq!(px(&f, 3, 22), px(&bg, 3, 22)); // outside the sprite
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
