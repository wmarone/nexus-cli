//! Draws a screen's static appearance into a 640x48 BGRA frame: background,
//! then each section left to right, its items top to bottom.
//!
//! Everything here is pure drawing (no device, no clock), so it can be
//! checked off-device. Animated images show their first frame.

use nexus_rs::screen::{NEXUS_FRAME_BYTES, NEXUS_HEIGHT, NEXUS_WIDTH};

use crate::config::{General, Item, Kind, Screen, TextSpec};
use crate::error::PlatformError;
use crate::framebuffer::{Rect, Rgb};
use crate::media::{self, Sprite};
use crate::plugins::{Flag, Place};
use crate::text::{TextRasterizer, TextStyle};

const WHITE: Rgb = Rgb(255, 255, 255);
/// The size of notes: placeholders and failures.
const NOTE_PX: usize = 14;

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

/// The rectangle of one item of the section laid out at `section`.
pub fn item_rect(section: Rect, item: &Item) -> Rect {
    Rect { y: section.y + item.top as usize, h: item.height as usize, ..section }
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

/// Render one screen over `background`. Items named in `flags` are marked as
/// unavailable.
pub fn render_screen(
    screen: &Screen,
    background: &[u8],
    flags: &[Flag],
    text: &mut dyn TextRasterizer,
) -> Result<Vec<u8>, PlatformError> {
    let mut frame = background.to_vec();
    for (section, rect) in screen.sections.iter().zip(layout(screen)) {
        for (index, item) in section.items.iter().enumerate() {
            let place = Place::item(screen, section, index);
            let flagged = flags.iter().any(|f| f.place == place);
            render_item(&mut Ctx { frame: &mut frame, text }, item, item_rect(rect, item), flagged)
                .map_err(|e| with_context(e, &screen.name, &section.name))?;
        }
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

fn render_item(c: &mut Ctx, item: &Item, rect: Rect, flagged: bool) -> Result<(), PlatformError> {
    match &item.kind {
        Kind::Image { path } => {
            let sprite = media::load_sprite(path)?;
            c.blit(&sprite, rect);
        }
        Kind::TextLabel { text, style } => {
            // Unsized text shrinks to fit a short stack entry.
            let size = style.size.unwrap_or_else(|| TextStyle::default().px_height.min(rect.h as u32 * 3 / 4));
            c.text(text, rect, &TextSpec { size: Some(size), ..style.clone() }, WHITE)?;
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

/// The opaque picture, `width` x `height`, of an item whose plugin has failed.
/// If the note cannot be drawn, the red box still is.
pub fn failure(width: usize, height: usize, note: &str, text: &mut dyn TextRasterizer) -> Vec<u8> {
    let mut frame = black();
    let rect = Rect { x: 0, y: 0, w: width.min(NEXUS_WIDTH), h: height.min(NEXUS_HEIGHT) };
    let _ = Ctx { frame: &mut frame, text }.unavailable(rect, note);
    let (rows, _) = frame.as_chunks::<{ NEXUS_WIDTH * 4 }>();
    rows.iter().take(rect.h).flat_map(|row| &row[..rect.w * 4]).copied().collect()
}

// ------------------------------------------------------------------ drawing

impl Ctx<'_> {
    /// One line of small text inside an item's outline.
    fn note(&mut self, note: &str, area: Rect, color: Rgb) -> Result<(), PlatformError> {
        // A short item has no room to spare around the text.
        let inside = area.inset(if area.h >= NOTE_PX + 6 { 3 } else { 1 });
        let small = TextSpec { size: Some(NOTE_PX.min(inside.h) as u32), ..TextSpec::default() };
        self.text(note, inside, &small, color)
    }

    /// A red box saying why an item does not work.
    fn unavailable(&mut self, area: Rect, note: &str) -> Result<(), PlatformError> {
        self.fill(area.inset(1), Rgb(64, 0, 0));
        self.outline(area.inset(1), Rgb(224, 48, 48));
        self.note(note, area, Rgb(255, 160, 160))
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
        let c = cfg("      - {name: a, width: 100, plugin: p}\n      - {name: b, width: 30, plugin: p}\n");
        let l = layout(&c.screens[0]);
        assert_eq!((l[0].x, l[0].w), (0, 100));
        assert_eq!((l[1].x, l[1].w, l[1].h), (100, 30, 48));
    }

    #[test]
    fn unused_width_stays_background() {
        let c = cfg("      - {name: a, width: 100, plugin: p}\n");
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
            place: Place::Section { screen: "a".into(), section: "b".into(), item: None },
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
    fn stack_items_are_drawn_where_they_are_placed() {
        let c = cfg(
            "      - name: s\n        width: 100\n        stack:\n\
             \x20         - {type: textlabel, text: tiny, height: 10}\n\
             \x20         - {plugin: p, height: 20}\n\
             \x20         - {type: textlabel, text: big, height: 12, size: 30}\n",
        );
        let flags = [Flag {
            place: Place::item(&c.screens[0], &c.screens[0].sections[0], 1),
            plugin: "p".into(),
            reason: "not loaded".into(),
        }];
        let mut rec = Recorder::default();
        let f = render_screen(&c.screens[0], &black(), &flags, &mut rec).unwrap();
        let asked: Vec<_> = rec.0.iter().map(|(t, s)| (t.as_str(), s.rect.y, s.rect.h, s.px_height)).collect();
        // 3 spare rows above, 3 below.
        assert_eq!(asked, [("tiny", 3, 10, 7), ("p: unavailable", 16, 14, 14), ("big", 33, 12, 30)]);
        assert_eq!(px(&f, 1, 14), Rgb(224, 48, 48), "the box outline");
        assert_eq!(px(&f, 50, 20), Rgb(64, 0, 0));
        assert_eq!(px(&f, 50, 12), BLACK, "outside the flagged item");
        assert_eq!(px(&f, 50, 33), BLACK);
    }

    #[test]
    fn failure_pictures_fit_the_item() {
        for (w, h) in [(10, 10), (320, 24), (640, 48)] {
            let mut rec = Recorder::default();
            let picture = failure(w, h, "why", &mut rec);
            assert_eq!(picture.len(), w * h * 4);
            let s = &rec.0.first().map(|(_, s)| (s.rect.y + s.rect.h, s.px_height));
            assert!(s.is_none_or(|(bottom, px)| bottom <= h && px <= 14), "{w}x{h}: {s:?}");
        }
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
