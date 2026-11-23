//! The `--config` YAML file: parsing and validation.
//!
//! Parsing goes in two steps. serde reads the file into permissive `Raw*`
//! structs (unknown keys are rejected), then `validate` turns those into the
//! typed `Config`, checking which fields each section type accepts and
//! reporting problems as `screen 'x', section 'y': ...`.
//!
//! Features whose design is still open (`action: custom`, `action: play`, the
//! `graph` type, data `source`s) are accepted and carried as placeholders;
//! `Config::warnings` lists them.

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use nexus_rs::screen::NEXUS_WIDTH;
use serde::Deserialize;
use serde::de::{self, MapAccess, Visitor};

use crate::framebuffer::Rgb;

pub const MIN_SECTION_WIDTH: u32 = 10;
pub const MAX_WIDTH: u32 = NEXUS_WIDTH as u32;
/// Smallest and largest `size` accepted for text (display is 48 px tall).
pub const MIN_TEXT_PX: u32 = 6;
pub const MAX_TEXT_PX: u32 = 48;
const DEFAULT_SAMPLE_RATE: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------- typed model

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub general: General,
    /// In file order; that is the swipe order (wrapping around).
    pub screens: Vec<Screen>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct General {
    /// Drawn behind every screen; shows through transparent sections.
    pub background: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Screen {
    pub name: String,
    /// Laid out left to right; the widths sum to at most 640.
    pub sections: Vec<Section>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Section {
    pub name: String,
    pub width: u32,
    pub kind: Kind,
}

/// Text overrides. `None` means "use the built-in default" (white, 30 px,
/// system UI font); that merge happens where the text is rendered.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TextSpec {
    pub font: Option<String>,
    pub size: Option<u32>,
    pub color: Option<Rgb>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Image { path: PathBuf },
    Button(Button),
    TextLabel { text: String, style: TextSpec },
    Data(Data),
    /// Placeholder: the type exists but is not designed yet.
    Graph { source: Option<String>, sample_rate: Duration, style: TextSpec },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Button {
    pub style: ButtonStyle,
    /// Caption; falls back to the section name.
    pub text: Option<String>,
    pub text_style: TextSpec,
    pub action: Action,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ButtonStyle {
    Win30,
    Win31,
    Win95,
    Win7,
    Macos7,
    Macos8,
    /// The image is the whole button face.
    Image(PathBuf),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Launch `target` (program plus arguments) and forget about it.
    Run { target: String },
    /// Placeholder: not defined yet. Intended for audio; `path` is the file
    /// to play, if any.
    Play { path: Option<PathBuf> },
    /// Placeholder: not defined yet.
    Custom { verb: Option<String> },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Data {
    pub visual: Visual,
    pub sample_rate: Duration,
    /// Placeholder: how a source is named is not defined yet.
    pub source: Option<String>,
    pub text_style: TextSpec,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Visual {
    Histogram,
    HistogramSmooth,
    Numeric,
    Text,
}

// --------------------------------------------------------------------- errors

#[derive(Debug, PartialEq)]
pub struct ConfigError(pub String);

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigError {}

fn err<T>(msg: impl Into<String>) -> Result<T, ConfigError> {
    Err(ConfigError(msg.into()))
}

// ------------------------------------------------------------------ raw (serde)

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    #[serde(default)]
    general: RawGeneral,
    screens: OrderedScreens,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawGeneral {
    background: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawScreen {
    sections: Vec<RawSection>,
}

/// A YAML map read in file order, rejecting repeated names.
struct OrderedScreens(Vec<(String, RawScreen)>);

impl<'de> Deserialize<'de> for OrderedScreens {
    fn deserialize<D: de::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = OrderedScreens;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a map of screen name to screen")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<Self::Value, A::Error> {
                let mut out: Vec<(String, RawScreen)> = Vec::new();
                while let Some((k, v)) = m.next_entry::<String, RawScreen>()? {
                    if out.iter().any(|(n, _)| *n == k) {
                        return Err(de::Error::custom(format!("duplicate screen '{k}'")));
                    }
                    out.push((k, v));
                }
                Ok(OrderedScreens(out))
            }
        }
        d.deserialize_map(V)
    }
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
enum RawType {
    Image,
    Button,
    Textlabel,
    Graph,
    Data,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
enum RawStyle {
    Win30,
    Win31,
    Win95,
    Win7,
    Macos7,
    Macos8,
    Image,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
enum RawAction {
    Run,
    Play,
    Custom,
}

/// Every key any section may carry; which ones are legal depends on `type`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct RawSection {
    name: String,
    width: u32,
    #[serde(rename = "type")]
    kind: RawType,
    path: Option<PathBuf>,
    text: Option<String>,
    font: Option<String>,
    size: Option<u32>,
    color: Option<String>,
    style: Option<RawStyle>,
    action: Option<RawAction>,
    target: Option<String>,
    verb: Option<String>,
    visual: Option<Visual>,
    sample_rate: Option<f64>,
    source: Option<String>,
}

// ------------------------------------------------------------------- loading

impl Config {
    /// Read, parse and validate `path`, and check that the files it names
    /// exist. Relative paths in the file are relative to the file's folder.
    pub fn load(path: &Path) -> Result<Config, ConfigError> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| ConfigError(format!("cannot read {}: {e}", path.display())))?;
        let base = path.parent().unwrap_or(Path::new("."));
        let cfg = Self::parse(&text, base)?;
        cfg.check_files()?;
        Ok(cfg)
    }

    /// Parse and validate YAML text. Does not touch the filesystem.
    pub fn parse(yaml: &str, base: &Path) -> Result<Config, ConfigError> {
        let raw: RawConfig = serde_yaml_ng::from_str(yaml).map_err(|e| ConfigError(e.to_string()))?;
        validate(raw, base)
    }

    /// Every file the config refers to.
    fn image_paths(&self) -> Vec<(String, &Path)> {
        let mut v = Vec::new();
        if let Some(p) = &self.general.background {
            v.push(("general.background".to_string(), p.as_path()));
        }
        for s in &self.screens {
            for sec in &s.sections {
                let p = match &sec.kind {
                    Kind::Image { path } => path,
                    Kind::Button(Button { style: ButtonStyle::Image(path), .. }) => path,
                    Kind::Button(Button { action: Action::Play { path: Some(path) }, .. }) => path,
                    _ => continue,
                };
                v.push((format!("screen '{}', section '{}'", s.name, sec.name), p.as_path()));
            }
        }
        v
    }

    fn check_files(&self) -> Result<(), ConfigError> {
        for (what, p) in self.image_paths() {
            if !p.is_file() {
                return err(format!("{what}: file not found: {}", p.display()));
            }
        }
        Ok(())
    }

    /// Notes about parts of the config that are accepted but not implemented.
    pub fn warnings(&self) -> Vec<String> {
        let mut w = Vec::new();
        for s in &self.screens {
            for sec in &s.sections {
                let at = format!("screen '{}', section '{}'", s.name, sec.name);
                match &sec.kind {
                    Kind::Graph { .. } => w.push(format!("{at}: type 'graph' is a placeholder")),
                    Kind::Button(b) => match &b.action {
                        Action::Play { .. } => {
                            w.push(format!("{at}: action 'play' is a placeholder"))
                        }
                        Action::Custom { .. } => {
                            w.push(format!("{at}: action 'custom' is a placeholder"))
                        }
                        Action::Run { .. } => {}
                    },
                    Kind::Data(d) if d.source.is_some() => {
                        w.push(format!("{at}: data 'source' is a placeholder"))
                    }
                    _ => {}
                }
            }
        }
        w
    }
}

// ---------------------------------------------------------------- validation

fn validate(raw: RawConfig, base: &Path) -> Result<Config, ConfigError> {
    let resolve = |p: PathBuf| if p.is_absolute() { p } else { base.join(p) };

    if raw.screens.0.is_empty() {
        return err("'screens' must define at least one screen");
    }
    let mut screens = Vec::new();
    for (name, rs) in raw.screens.0 {
        if rs.sections.is_empty() {
            return err(format!("screen '{name}': 'sections' must not be empty"));
        }
        let mut sections: Vec<Section> = Vec::new();
        let mut total = 0u32;
        for (i, r) in rs.sections.into_iter().enumerate() {
            let at = format!("screen '{name}', section {} ('{}')", i + 1, r.name);
            if r.name.trim().is_empty() {
                return err(format!("screen '{name}', section {}: 'name' must not be empty", i + 1));
            }
            if sections.iter().any(|s| s.name == r.name) {
                return err(format!("{at}: duplicate section name in this screen"));
            }
            if !(MIN_SECTION_WIDTH..=MAX_WIDTH).contains(&r.width) {
                return err(format!(
                    "{at}: width {} is outside {MIN_SECTION_WIDTH}..={MAX_WIDTH}",
                    r.width
                ));
            }
            total += r.width;
            let (width, section_name) = (r.width, r.name.clone());
            let kind = build_kind(r, &resolve).map_err(|e| ConfigError(format!("{at}: {}", e.0)))?;
            sections.push(Section { name: section_name, width, kind });
        }
        if total > MAX_WIDTH {
            return err(format!(
                "screen '{name}': sections are {total} px wide in total, more than the {MAX_WIDTH} px display"
            ));
        }
        screens.push(Screen { name, sections });
    }
    Ok(Config {
        general: General { background: raw.general.background.map(resolve) },
        screens,
    })
}


fn parse_color(s: &str) -> Result<Rgb, ConfigError> {
    let h = s.strip_prefix('#').unwrap_or(s);
    let bad = || ConfigError(format!("color '{s}' is not #RRGGBB or #RGB"));
    if !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad());
    }
    let v = |i: usize, n: usize| u8::from_str_radix(&h[i..i + n], 16).map_err(|_| bad());
    match h.len() {
        6 => Ok(Rgb(v(0, 2)?, v(2, 2)?, v(4, 2)?)),
        3 => Ok(Rgb(v(0, 1)? * 17, v(1, 1)? * 17, v(2, 1)? * 17)),
        _ => Err(bad()),
    }
}

fn text_spec(r: &RawSection) -> Result<TextSpec, ConfigError> {
    if let Some(sz) = r.size {
        if !(MIN_TEXT_PX..=MAX_TEXT_PX).contains(&sz) {
            return err(format!("size {sz} is outside {MIN_TEXT_PX}..={MAX_TEXT_PX}"));
        }
    }
    if r.font.as_deref().is_some_and(|f| f.trim().is_empty()) {
        return err("'font' must not be empty");
    }
    Ok(TextSpec {
        font: r.font.clone(),
        size: r.size,
        color: r.color.as_deref().map(parse_color).transpose()?,
    })
}

fn sample_rate(r: &RawSection) -> Result<Duration, ConfigError> {
    match r.sample_rate {
        None => Ok(DEFAULT_SAMPLE_RATE),
        Some(s) if s.is_finite() && (0.1..=3_600.0).contains(&s) => Ok(Duration::from_secs_f64(s)),
        Some(s) => err(format!("sample-rate {s} is outside 0.1..=3600 seconds")),
    }
}

fn build_kind(r: RawSection, resolve: &impl Fn(PathBuf) -> PathBuf) -> Result<Kind, ConfigError> {
    // Which keys each type takes, besides the text trio (font, size, color),
    // which every type but `image` takes.
    let (type_name, extra): (&str, &[&str]) = match r.kind {
        RawType::Image => ("image", &["path"]),
        RawType::Button => {
            ("button", &["path", "text", "style", "action", "target", "verb"])
        }
        RawType::Textlabel => ("textlabel", &["text"]),
        RawType::Graph => ("graph", &["source", "sample-rate"]),
        RawType::Data => ("data", &["visual", "source", "sample-rate"]),
    };
    let text_ok = r.kind != RawType::Image;
    let present = [
        ("path", r.path.is_some()),
        ("text", r.text.is_some()),
        ("font", r.font.is_some()),
        ("size", r.size.is_some()),
        ("color", r.color.is_some()),
        ("style", r.style.is_some()),
        ("action", r.action.is_some()),
        ("target", r.target.is_some()),
        ("verb", r.verb.is_some()),
        ("visual", r.visual.is_some()),
        ("sample-rate", r.sample_rate.is_some()),
        ("source", r.source.is_some()),
    ];
    for (field, set) in present {
        let is_text = matches!(field, "font" | "size" | "color");
        if set && !extra.contains(&field) && !(is_text && text_ok) {
            return err(format!("'{field}' does not apply to type '{type_name}'"));
        }
    }

    match r.kind {
        RawType::Image => match r.path {
            Some(p) => Ok(Kind::Image { path: resolve(p) }),
            None => err("'path' is required for type 'image'"),
        },
        RawType::Textlabel => {
            let Some(text) = r.text.clone() else {
                return err("'text' is required for type 'textlabel'");
            };
            Ok(Kind::TextLabel { text, style: text_spec(&r)? })
        }
        RawType::Graph => Ok(Kind::Graph {
            source: r.source.clone(),
            sample_rate: sample_rate(&r)?,
            style: text_spec(&r)?,
        }),
        RawType::Data => {
            let Some(visual) = r.visual else {
                return err("'visual' is required for type 'data'");
            };
            Ok(Kind::Data(Data {
                visual,
                sample_rate: sample_rate(&r)?,
                source: r.source.clone(),
                text_style: text_spec(&r)?,
            }))
        }
        RawType::Button => {
            let Some(raw_action) = r.action else {
                return err("'action' is required for type 'button'");
            };
            let style = match r.style.unwrap_or(RawStyle::Win95) {
                RawStyle::Win30 => ButtonStyle::Win30,
                RawStyle::Win31 => ButtonStyle::Win31,
                RawStyle::Win95 => ButtonStyle::Win95,
                RawStyle::Win7 => ButtonStyle::Win7,
                RawStyle::Macos7 => ButtonStyle::Macos7,
                RawStyle::Macos8 => ButtonStyle::Macos8,
                RawStyle::Image => match &r.path {
                    Some(p) => ButtonStyle::Image(resolve(p.clone())),
                    None => return err("style 'image' requires 'path'"),
                },
            };
            if r.path.is_some() && r.style != Some(RawStyle::Image) && raw_action != RawAction::Play {
                return err("'path' only applies to a button with style 'image' or action 'play'");
            }
            if r.style == Some(RawStyle::Image) && raw_action == RawAction::Play {
                // Both would read `path`; how to name two files is undecided.
                return err("style 'image' cannot be combined with action 'play' yet (both use 'path')");
            }
            if r.target.is_some() && raw_action != RawAction::Run {
                return err("'target' only applies to action 'run'");
            }
            if r.verb.is_some() && raw_action != RawAction::Custom {
                return err("'verb' only applies to action 'custom'");
            }
            let action = match raw_action {
                RawAction::Run => match r.target.clone() {
                    Some(t) if !t.trim().is_empty() => Action::Run { target: t },
                    _ => return err("action 'run' requires a non-empty 'target'"),
                },
                RawAction::Play => Action::Play { path: r.path.clone().map(resolve) },
                RawAction::Custom => Action::Custom { verb: r.verb.clone() },
            };
            Ok(Kind::Button(Button {
                style,
                text: r.text.clone(),
                text_style: text_spec(&r)?,
                action,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(y: &str) -> Result<Config, ConfigError> {
        Config::parse(y, Path::new("/base"))
    }

    fn err_of(y: &str) -> String {
        parse(y).expect_err("should be rejected").0
    }

    const FULL: &str = r##"
general:
  background: bg.gif
screens:
  main:
    sections:
      - name: pic
        width: 160
        type: image
        path: pics/a.png
      - name: go
        width: 160
        type: button
        style: win31
        action: run
        target: "notepad.exe a.txt"
        text: Edit
        color: "#f80"
      - name: cpu
        width: 320
        type: data
        visual: histogram-smooth
        sample-rate: 2.5
        source: cpu.load
        size: 20
  secondary:
    sections:
      - name: label
        width: 100
        type: textlabel
        text: hello
        font: Consolas
"##;

    #[test]
    fn full_config_parses_in_order_with_resolved_paths() {
        let c = parse(FULL).unwrap();
        assert_eq!(c.general.background, Some(PathBuf::from("/base/bg.gif")));
        let names: Vec<_> = c.screens.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["main", "secondary"]);
        let main = &c.screens[0];
        assert_eq!(main.sections.iter().map(|s| s.width).sum::<u32>(), 640);
        assert_eq!(main.sections[0].kind, Kind::Image { path: PathBuf::from("/base/pics/a.png") });
        let Kind::Button(b) = &main.sections[1].kind else { panic!() };
        assert_eq!(b.style, ButtonStyle::Win31);
        assert_eq!(b.action, Action::Run { target: "notepad.exe a.txt".into() });
        assert_eq!(b.text.as_deref(), Some("Edit"));
        assert_eq!(b.text_style, TextSpec { font: None, size: None, color: Some(Rgb(255, 136, 0)) });
        let Kind::Data(d) = &main.sections[2].kind else { panic!() };
        assert_eq!(d.visual, Visual::HistogramSmooth);
        assert_eq!(d.sample_rate, Duration::from_millis(2500));
        assert_eq!(d.text_style.size, Some(20));
    }

    #[test]
    fn play_takes_an_optional_audio_path() {
        let y = |b: &str| format!("screens:\n  a:\n    sections: [{{name: x, width: 50, type: button, action: play{b}}}]\n");
        let c = parse(&y(", path: sounds/a.wav")).unwrap();
        let Kind::Button(b) = &c.screens[0].sections[0].kind else { panic!() };
        assert_eq!(b.action, Action::Play { path: Some(PathBuf::from("/base/sounds/a.wav")) });
        let c = parse(&y("")).unwrap();
        let Kind::Button(b) = &c.screens[0].sections[0].kind else { panic!() };
        assert_eq!(b.action, Action::Play { path: None });
    }

    #[test]
    fn text_defaults_stay_unset() {
        let c = parse("screens:\n  a:\n    sections:\n      - {name: t, width: 50, type: textlabel, text: hi}\n")
            .unwrap();
        let Kind::TextLabel { style, .. } = &c.screens[0].sections[0].kind else { panic!() };
        assert_eq!(*style, TextSpec::default());
    }

    #[test]
    fn placeholders_warn_but_parse() {
        let c = parse(
            "screens:\n  a:\n    sections:\n\
             \x20     - {name: p, width: 50, type: button, action: custom, verb: x}\n\
             \x20     - {name: q, width: 50, type: button, action: play}\n\
             \x20     - {name: g, width: 50, type: graph}\n\
             \x20     - {name: d, width: 50, type: data, visual: text, source: s}\n",
        )
        .unwrap();
        assert_eq!(c.warnings().len(), 4, "{:?}", c.warnings());
    }

    #[test]
    fn original_duplicate_section_keys_are_rejected() {
        let e = err_of(
            "screens:\n  main:\n    section:\n      name: a\n    section:\n      name: b\n",
        );
        assert!(e.contains("section"), "{e}");
    }

    #[test]
    fn duplicate_screen_rejected() {
        let e = err_of(
            "screens:\n  a:\n    sections: [{name: x, width: 50, type: graph}]\n  a:\n    sections: [{name: x, width: 50, type: graph}]\n",
        );
        assert!(e.contains("duplicate"), "{e}");
    }

    #[test]
    fn width_limits() {
        let one = |w: u32| format!("screens:\n  a:\n    sections: [{{name: x, width: {w}, type: graph}}]\n");
        assert!(parse(&one(10)).is_ok());
        assert!(parse(&one(640)).is_ok());
        assert!(err_of(&one(9)).contains("width 9"));
        assert!(err_of(&one(641)).contains("width 641"));
        let sum = "screens:\n  a:\n    sections:\n      - {name: x, width: 320, type: graph}\n      - {name: y, width: 321, type: graph}\n";
        let e = err_of(sum);
        assert!(e.contains("641 px") && e.contains("screen 'a'"), "{e}");
        let exact = sum.replace("321", "320");
        assert!(parse(&exact).is_ok());
    }

    #[test]
    fn missing_and_misplaced_fields() {
        let sec = |body: &str| format!("screens:\n  a:\n    sections:\n      - {{name: x, width: 50, {body}}}\n");
        assert!(err_of(&sec("type: image")).contains("'path' is required"));
        assert!(err_of(&sec("type: textlabel")).contains("'text' is required"));
        assert!(err_of(&sec("type: data")).contains("'visual' is required"));
        assert!(err_of(&sec("type: button")).contains("'action' is required"));
        assert!(err_of(&sec("type: button, action: run")).contains("requires a non-empty 'target'"));
        assert!(err_of(&sec("type: image, path: a.png, color: red")).contains("'color' does not apply to type 'image'"));
        assert!(err_of(&sec("type: textlabel, text: t, path: a.png")).contains("'path' does not apply to type 'textlabel'"));
        assert!(err_of(&sec("type: button, action: run, target: a, verb: v")).contains("'verb' only applies"));
        assert!(err_of(&sec("type: button, action: custom, target: a")).contains("'target' only applies"));
        assert!(err_of(&sec("type: button, action: play, target: a")).contains("'target' only applies"));
        assert!(err_of(&sec("type: button, action: run, target: a, path: a.png")).contains("'path' only applies"));
        assert!(err_of(&sec("type: button, action: play, style: image, path: a.png")).contains("cannot be combined"));
        assert!(err_of(&sec("type: button, action: play, style: image")).contains("requires 'path'"));
        assert!(err_of(&sec("type: nonsense")).contains("nonsense"));
        assert!(err_of(&sec("type: graph, colour: red")).contains("colour"));
    }

    #[test]
    fn text_options_validated() {
        let sec = |body: &str| format!("screens:\n  a:\n    sections:\n      - {{name: x, width: 50, type: textlabel, text: t, {body}}}\n");
        assert!(parse(&sec("color: '#abcdef', size: 6")).is_ok());
        assert!(parse(&sec("color: 'ABC', size: 48")).is_ok());
        assert!(err_of(&sec("size: 5")).contains("size 5"));
        assert!(err_of(&sec("size: 49")).contains("size 49"));
        assert!(err_of(&sec("color: 'ggg'")).contains("color"));
        assert!(err_of(&sec("color: '#12345'")).contains("color"));
        assert!(err_of(&sec("font: ''")).contains("font"));
    }

    #[test]
    fn structural_errors() {
        assert!(err_of("screens: {}\n").contains("at least one screen"));
        assert!(err_of("screens:\n  a:\n    sections: []\n").contains("must not be empty"));
        assert!(err_of("screens:\n  a:\n    sections: [{name: x, width: 50, type: graph}, {name: x, width: 50, type: graph}]\n").contains("duplicate section name"));
        assert!(err_of("general: {}\n").contains("screens"));
        assert!(err_of("bogus: 1\nscreens: {}\n").contains("bogus"));
    }

    #[test]
    fn sample_rate_limits() {
        let sec = |v: &str| format!("screens:\n  a:\n    sections: [{{name: x, width: 50, type: graph, sample-rate: {v}}}]\n");
        assert!(parse(&sec("0.1")).is_ok());
        assert!(parse(&sec("3600")).is_ok());
        assert!(err_of(&sec("3600.5")).contains("sample-rate"));
        assert!(err_of(&sec("0")).contains("sample-rate"));
        assert!(err_of(&sec("-3")).contains("sample-rate"));
    }

    #[test]
    fn load_checks_image_files_exist() {
        let dir = std::env::temp_dir().join(format!("nexus-cfg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let yaml = dir.join("c.yaml");
        std::fs::write(
            &yaml,
            "screens:\n  a:\n    sections: [{name: x, width: 50, type: image, path: missing.gif}]\n",
        )
        .unwrap();
        let e = Config::load(&yaml).unwrap_err().0;
        assert!(e.contains("file not found") && e.contains("missing.gif") && e.contains("section 'x'"), "{e}");
        std::fs::write(dir.join("missing.gif"), b"x").unwrap();
        assert!(Config::load(&yaml).is_ok());
        assert!(Config::load(&dir.join("nope.yaml")).unwrap_err().0.contains("cannot read"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
