//! Draws a screen's static appearance into a 640x48 BGRA frame: background,
//! then each section left to right.
//!
//! Everything here is pure drawing (no device, no clock), so it can be
//! checked off-device. Data sections show made-up sample values until real
//! sampling exists, and animated images show their first frame.

use nexus_rs::screen::{NEXUS_FRAME_BYTES, NEXUS_HEIGHT, NEXUS_WIDTH};

use crate::config::{Data, General, Kind, Screen, Section, TextSpec, Visual};
use crate::error::PlatformError;
use crate::framebuffer::{Rect, Rgb};
use crate::media::{self, Sprite};
use crate::plugins::{Flag, Place};
use crate::text::{TextRasterizer, TextStyle};

const WHITE: Rgb = Rgb(255, 255, 255);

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

/// Render one screen over `background`. Sections named in `flags` are marked
/// as unavailable.
pub fn render_screen(
    screen: &Screen,
    background: &[u8],
    flags: &[Flag],
    text: &mut dyn TextRasterizer,
) -> Result<Vec<u8>, PlatformError> {
    let mut frame = background.to_vec();
    for (section, rect) in screen.sections.iter().zip(layout(screen)) {
        let flagged = flags.iter().any(|f| {
            matches!(&f.place, Place::Section { screen: sc, section: se } if *sc == screen.name && *se == section.name)
        });
        render_section(&mut Ctx { frame: &mut frame, text }, section, rect, flagged)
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

fn render_section(c: &mut Ctx, section: &Section, rect: Rect, flagged: bool) -> Result<(), PlatformError> {
    match &section.kind {
        Kind::Image { path } => {
            let sprite = media::load_sprite(path)?;
            c.blit(&sprite, rect);
        }
        Kind::TextLabel { text, style } => c.text(text, rect, style, WHITE)?,
        Kind::Data(d) => draw_data(c, d, &section.name, rect)?,
        Kind::Graph { .. } => {
            // Placeholder: an outlined box so the reserved space is visible.
            c.outline(rect.inset(1), Rgb(96, 96, 96));
            let small = TextSpec { size: Some(14), ..TextSpec::default() };
            c.text("graph (placeholder)", rect.inset(3), &small, Rgb(160, 160, 160))?;
        }
        Kind::Plugin(p) if flagged => c.unavailable(rect, &format!("{}: unavailable", p.plugin))?,
        Kind::Plugin(p) => {
            // Shown until the instance draws its first picture.
            c.outline(rect.inset(1), Rgb(96, 96, 96));
            c.note(&p.plugin, rect, Rgb(160, 160, 160))?;
        }
    }
    Ok(())
}

/// The opaque `width` x 48 picture of a section whose plugin has failed. If
/// the note cannot be drawn, the red box still is.
pub fn failure(width: usize, note: &str, text: &mut dyn TextRasterizer) -> Vec<u8> {
    let mut frame = black();
    let rect = Rect { x: 0, y: 0, w: width.min(NEXUS_WIDTH), h: NEXUS_HEIGHT };
    let _ = Ctx { frame: &mut frame, text }.unavailable(rect, note);
    let (rows, _) = frame.as_chunks::<{ NEXUS_WIDTH * 4 }>();
    rows.iter().flat_map(|row| &row[..rect.w * 4]).copied().collect()
}

// ------------------------------------------------------------------ drawing

impl Ctx<'_> {
    /// One line of small text inside a section's outline.
    fn note(&mut self, note: &str, section: Rect, color: Rgb) -> Result<(), PlatformError> {
        let small = TextSpec { size: Some(14), ..TextSpec::default() };
        self.text(note, section.inset(3), &small, color)
    }

    /// A red box saying why a section does not work.
    fn unavailable(&mut self, section: Rect, note: &str) -> Result<(), PlatformError> {
        self.fill(section.inset(1), Rgb(64, 0, 0));
        self.outline(section.inset(1), Rgb(224, 48, 48));
        self.note(note, section, Rgb(255, 160, 160))
    }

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

    /// A 1 px frame just inside `r`.
    fn outline(&mut self, r: Rect, c: Rgb) {
        if r.w == 0 || r.h == 0 {
            return;
        }
        for x in r.x..r.x + r.w {
            self.set(x, r.y, c);
            self.set(x, r.y + r.h - 1, c);
        }
        for y in r.y..r.y + r.h {
            self.set(r.x, y, c);
            self.set(r.x + r.w - 1, y, c);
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

    const BLACK: Rgb = Rgb(0, 0, 0);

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
        render_screen(&c.screens[0], &black(), &[], rec).unwrap()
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
        let c = cfg("      - {name: a, width: 100, type: graph}\n");
        let bg: Vec<u8> = [10, 20, 30, 255].repeat(NEXUS_FRAME_BYTES / 4);
        let f = render_screen(&c.screens[0], &bg, &[], &mut Recorder::default()).unwrap();
        assert_eq!(px(&f, 500, 24), Rgb(30, 20, 10));
        assert_eq!(px(&f, 1, 24), Rgb(96, 96, 96)); // the outline
        assert_eq!(px(&f, 0, 24), Rgb(30, 20, 10)); // outside it the background shows
    }

    #[test]
    fn plugin_sections_show_a_placeholder_and_flags_stand_out() {
        let c = cfg("      - {name: a, width: 100, plugin: one}\n      - {name: b, width: 100, plugin: two}\n");
        let flags = [Flag {
            place: Place::Section { screen: "a".into(), section: "b".into() },
            plugin: "two".into(),
            reason: "not loaded".into(),
        }];
        let mut rec = Recorder::default();
        let f = render_screen(&c.screens[0], &black(), &flags, &mut rec).unwrap();
        let drawn: Vec<_> = rec.0.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(drawn, ["one", "two: unavailable"]);
        assert_eq!(px(&f, 50, 24), BLACK);
        assert_eq!(px(&f, 150, 24), Rgb(64, 0, 0));
        assert_eq!(px(&f, 101, 24), Rgb(224, 48, 48));
    }

    #[test]
    fn label_text_defaults_and_overrides() {
        let c = cfg(
            "      - {name: plain, width: 100, type: textlabel, text: yo}\n\
             \x20     - {name: styled, width: 100, type: textlabel, text: Hi, font: Consolas, size: 20, color: '#ff0000'}\n",
        );
        let mut rec = Recorder::default();
        render(&c, &mut rec);
        let (t0, s0) = &rec.0[0];
        assert_eq!((t0.as_str(), s0.px_height, s0.fg), ("yo", 30, WHITE));
        assert_eq!(s0.rect, Rect { x: 0, y: 0, w: 100, h: 48 });
        assert!(s0.font.is_none());
        let (t1, s1) = &rec.0[1];
        assert_eq!((t1.as_str(), s1.px_height, s1.fg, s1.font.as_deref()), ("Hi", 20, Rgb(255, 0, 0), Some("Consolas")));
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
        let f = render_screen(&c.screens[0], &bg, &[], &mut Recorder::default()).unwrap();
        // Centered in a 10x48 section: image x 3..7, y 23..25.
        assert_eq!(px(&f, 3, 23), Rgb(255, 0, 0));
        assert_eq!(px(&f, 5, 23), px(&bg, 5, 23)); // transparent: background shows through
        assert_eq!(px(&f, 3, 22), px(&bg, 3, 22)); // outside the sprite
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
