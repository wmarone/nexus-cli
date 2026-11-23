//! Linux backend: no device transport yet (hidraw comes later); text is
//! rendered with a system TTF so layouts can be checked without hardware.

use crate::error::PlatformError;
use crate::framebuffer::{Framebuffer, Rgb};
use crate::text::{TextLayer, TextRasterizer, TextStyle};
use nexus_rs::device::{FEATURE_REPORT_BYTES, Nexus, Transport};
use nexus_rs::protocol::IMAGE_PACKET_BYTES;
use nexus_rs::touch::TOUCH_PACKET_BYTES;

pub struct HidTransport;

impl Transport for HidTransport {
    type Error = PlatformError;
    fn write_image(&mut self, _: &[u8; IMAGE_PACKET_BYTES], _: u32) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported("Linux transport"))
    }
    fn read_touch(&mut self, _: &mut [u8; TOUCH_PACKET_BYTES], _: u32) -> Result<Option<usize>, PlatformError> {
        Err(PlatformError::Unsupported("Linux transport"))
    }
    fn set_feature(&mut self, _: &[u8; FEATURE_REPORT_BYTES], _: u32) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported("Linux transport"))
    }
}

pub fn open() -> Result<Nexus<HidTransport>, PlatformError> {
    Err(PlatformError::Unsupported("Linux transport"))
}

/// Text with `fontdue` and a TTF found under /usr/share/fonts. This exists so
/// layouts can be rendered and checked off-device; `style.font` is matched
/// against font file names.
pub struct SystemText {
    default: fontdue::Font,
}

const DEFAULT_FONTS: [&str; 4] = ["DejaVuSans.ttf", "LiberationSans-Regular.ttf", "Lato-Regular.ttf", "Ubuntu-R.ttf"];

fn font_files() -> Vec<std::path::PathBuf> {
    fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>, depth: u32) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() && depth < 4 {
                walk(&p, out, depth + 1);
            } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("ttf")) {
                out.push(p);
            }
        }
    }
    let mut v = Vec::new();
    walk(std::path::Path::new("/usr/share/fonts"), &mut v, 0);
    v.sort();
    v
}

fn load_font(path: &std::path::Path) -> Option<fontdue::Font> {
    fontdue::Font::from_bytes(std::fs::read(path).ok()?, fontdue::FontSettings::default()).ok()
}

impl SystemText {
    pub fn new() -> Result<Self, PlatformError> {
        let files = font_files();
        let pick = DEFAULT_FONTS
            .iter()
            .find_map(|n| files.iter().find(|p| p.file_name().is_some_and(|f| f == *n)))
            .or(files.first());
        let default = pick
            .and_then(|p| load_font(p))
            .ok_or_else(|| PlatformError::Font("no TTF font found under /usr/share/fonts".into()))?;
        Ok(Self { default })
    }

    /// First font whose file name contains `name` (ignoring case and spaces).
    fn find(&self, name: &str) -> Option<fontdue::Font> {
        let want: String = name.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_lowercase();
        font_files().iter().find_map(|p| {
            let stem = p.file_stem()?.to_string_lossy().to_lowercase();
            (stem.replace('-', "").contains(&want) || stem.contains(&want)).then(|| load_font(p)).flatten()
        })
    }
}

impl TextRasterizer for SystemText {
    fn draw(&mut self, text: &str, style: &TextStyle) -> Result<TextLayer, PlatformError> {
        let found = style.font.as_deref().and_then(|n| self.find(n));
        let font = found.as_ref().unwrap_or(&self.default);
        let px = style.px_height as f32;
        let r = style.rect;

        // Glyphs with their advance; trim with an ellipsis if too wide.
        let glyphs = |s: &str| -> Vec<(fontdue::Metrics, Vec<u8>)> { s.chars().map(|c| font.rasterize(c, px)).collect() };
        let width = |g: &[(fontdue::Metrics, Vec<u8>)]| g.iter().map(|(m, _)| m.advance_width).sum::<f32>();
        let mut g = glyphs(text);
        if width(&g) > r.w as f32 {
            let dots = glyphs("\u{2026}");
            while !g.is_empty() && width(&g) + width(&dots) > r.w as f32 {
                g.pop();
            }
            g.extend(dots);
        }

        let lm = font.horizontal_line_metrics(px);
        let (ascent, descent) = lm.map(|l| (l.ascent, l.descent)).unwrap_or((px * 0.8, -px * 0.2));
        let baseline = r.y as f32 + (r.h as f32 - (ascent - descent)) / 2.0 + ascent;
        let mut pen = r.x as f32 + (r.w as f32 - width(&g)).max(0.0) / 2.0;

        let mut layer = TextLayer::transparent();
        let Rgb(fr, fg, fb) = style.fg;
        let data = layer.data_mut();
        for (m, cov) in &g {
            let gx = (pen + m.xmin as f32).round() as i64;
            let gy = (baseline - m.height as f32 - m.ymin as f32).round() as i64;
            for row in 0..m.height {
                for col in 0..m.width {
                    let (x, y) = (gx + col as i64, gy + row as i64);
                    let inside = x >= r.x as i64 && x < (r.x + r.w) as i64 && y >= r.y as i64 && y < (r.y + r.h) as i64;
                    if !inside {
                        continue;
                    }
                    let a = cov[row * m.width + col] as u32;
                    let o = (y as usize * Framebuffer::WIDTH + x as usize) * 4;
                    let pm = |c: u8| ((c as u32 * a + 127) / 255) as u8;
                    // Overlapping glyph edges: keep the stronger coverage.
                    if data[o + 3] < a as u8 {
                        data[o..o + 4].copy_from_slice(&[pm(fb), pm(fg), pm(fr), a as u8]);
                    }
                }
            }
            pen += m.advance_width;
        }
        Ok(layer)
    }
}

/// Make Ctrl+C set `flag` instead of killing the process mid-frame.
/// Not implemented yet: the default handler terminates the process.
pub fn install_interrupt_flag(_flag: &'static std::sync::atomic::AtomicBool) {}
