//! The `--config` YAML file: parsing and validation.
//!
//! Parsing goes in two steps. serde reads the file into permissive `Raw*`
//! structs (unknown keys are rejected), then `validate` turns those into the
//! typed `Config`, checking which fields each section type accepts and
//! reporting problems as `screen 'x', section 'y': ...`.
//!
//! A section has either a `type`, drawn by this application, or a `plugin`.
//! Data sources for plugins are declared in the top-level `sources` block.
//!
//! Features whose design is still open (the `graph` type, the `data` type's
//! `source`) are accepted and carried as placeholders; `Config::warnings`
//! lists them.

use std::fmt;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::time::Duration;

use nexus_rs::screen::NEXUS_WIDTH;
use serde::Deserialize;
use serde::de::{self, MapAccess, Visitor};
use serde_yaml_ng::Value;

use crate::framebuffer::Rgb;

pub const MIN_SECTION_WIDTH: u32 = 10;
pub const MAX_WIDTH: u32 = NEXUS_WIDTH as u32;
/// Smallest and largest `size` accepted for text (display is 48 px tall).
pub const MIN_TEXT_PX: u32 = 6;
pub const MAX_TEXT_PX: u32 = 48;
const DEFAULT_INTERVAL: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------- typed model

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub general: General,
    /// Data sources for plugins, in file order.
    pub sources: Vec<Source>,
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

/// Where a section is in the config.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SectionId {
    pub screen: usize,
    pub section: usize,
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
    TextLabel { text: String, style: TextSpec },
    Data(Data),
    /// Placeholder: the type exists but is not designed yet.
    Graph { source: Option<String>, sample_rate: Duration, style: TextSpec },
    Plugin(PluginSection),
}

/// A section drawn (and, if interactive, touched) by a plugin.
#[derive(Debug, Clone, PartialEq)]
pub struct PluginSection {
    pub plugin: String,
    /// The `config` block as YAML, for the plugin; empty if there is none.
    pub config: String,
    /// What `source` names, for visuals. Empty if there is no `source`.
    pub sources: Vec<SourceRef>,
}

/// `cpu` (every series of a source) or `cpu.total` (one of them).
#[derive(Debug, Clone, PartialEq)]
pub struct SourceRef {
    pub source: String,
    #[allow(dead_code)] // Resolved once sources run.
    pub series: Option<String>,
}

/// An entry of the `sources` block.
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    pub name: String,
    pub plugin: String,
    #[allow(dead_code)] // Used once sources run.
    pub update_interval: Duration,
    /// As [`PluginSection::config`].
    #[allow(dead_code)] // Passed to the plugin once sources run.
    pub config: String,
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
    #[serde(default)]
    sources: Ordered<RawSource>,
    screens: Ordered<RawScreen>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct RawSource {
    plugin: String,
    update_interval: Option<f64>,
    config: Option<Value>,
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
struct Ordered<T>(Vec<(String, T)>);

impl<T> Default for Ordered<T> {
    fn default() -> Self {
        Ordered(Vec::new())
    }
}

/// What the entries of an [`Ordered`] map are called in messages.
trait Entry {
    const WHAT: &'static str;
}
impl Entry for RawScreen {
    const WHAT: &'static str = "screen";
}
impl Entry for RawSource {
    const WHAT: &'static str = "source";
}

impl<'de, T: Deserialize<'de> + Entry> Deserialize<'de> for Ordered<T> {
    fn deserialize<D: de::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de> + Entry> Visitor<'de> for V<T> {
            type Value = Ordered<T>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "a map of {0} name to {0}", T::WHAT)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<Self::Value, A::Error> {
                let mut out: Vec<(String, T)> = Vec::new();
                while let Some((k, v)) = m.next_entry::<String, T>()? {
                    if out.iter().any(|(n, _)| *n == k) {
                        return Err(de::Error::custom(format!("duplicate {} '{k}'", T::WHAT)));
                    }
                    out.push((k, v));
                }
                Ok(Ordered(out))
            }
        }
        d.deserialize_map(V(PhantomData))
    }
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
enum RawType {
    Image,
    Textlabel,
    Graph,
    Data,
}

/// Every key any section may carry; which ones are legal depends on `type`
/// or `plugin`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct RawSection {
    name: String,
    width: u32,
    #[serde(rename = "type")]
    kind: Option<RawType>,
    plugin: Option<String>,
    config: Option<Value>,
    path: Option<PathBuf>,
    text: Option<String>,
    font: Option<String>,
    size: Option<u32>,
    color: Option<String>,
    visual: Option<Visual>,
    sample_rate: Option<f64>,
    /// A name, or for a plugin a list of names.
    source: Option<Value>,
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
                let Kind::Image { path } = &sec.kind else { continue };
                v.push((format!("screen '{}', section '{}'", s.name, sec.name), path.as_path()));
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
        if !self.sources.is_empty() {
            w.push("data sources are not run yet".to_string());
        }
        for s in &self.screens {
            for sec in &s.sections {
                let at = format!("screen '{}', section '{}'", s.name, sec.name);
                match &sec.kind {
                    Kind::Graph { .. } => w.push(format!("{at}: type 'graph' is a placeholder")),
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
    let mut sources = Vec::new();
    for (name, rs) in raw.sources.0 {
        let source = build_source(&name, rs).map_err(|e| ConfigError(format!("source '{name}': {}", e.0)))?;
        sources.push(source);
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
            let kind = build_kind(r, &sources, &resolve).map_err(|e| ConfigError(format!("{at}: {}", e.0)))?;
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
        sources,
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

/// A time between samples, given in seconds under `key`.
fn interval(key: &str, seconds: Option<f64>) -> Result<Duration, ConfigError> {
    match seconds {
        None => Ok(DEFAULT_INTERVAL),
        Some(s) if s.is_finite() && (0.1..=3_600.0).contains(&s) => Ok(Duration::from_secs_f64(s)),
        Some(s) => err(format!("{key} {s} is outside 0.1..=3600 seconds")),
    }
}

/// A `config` block as YAML text, to hand to a plugin.
fn config_block(block: Option<Value>) -> Result<String, ConfigError> {
    match block {
        None | Some(Value::Null) => Ok(String::new()),
        Some(v) => serde_yaml_ng::to_string(&v).map_err(|e| ConfigError(format!("config: {e}"))),
    }
}

fn plugin_name(name: String) -> Result<String, ConfigError> {
    if name.is_empty() {
        return err("'plugin' must not be empty");
    }
    Ok(name)
}

fn build_source(name: &str, r: RawSource) -> Result<Source, ConfigError> {
    if name.trim().is_empty() {
        return err("a source name must not be empty");
    }
    if name.contains('.') {
        return err("a source name cannot contain a dot");
    }
    Ok(Source {
        name: name.to_string(),
        plugin: plugin_name(r.plugin)?,
        update_interval: interval("update-interval", r.update_interval)?,
        config: config_block(r.config)?,
    })
}

/// A plugin section's `source`: one name or a list, each naming a declared
/// source, optionally followed by `.series`.
fn source_refs(value: Option<Value>, sources: &[Source]) -> Result<Vec<SourceRef>, ConfigError> {
    let bad = || ConfigError("'source' must be a name or a list of names".to_string());
    let names = match value {
        None => return Ok(Vec::new()),
        Some(Value::Sequence(list)) if !list.is_empty() => list,
        Some(one) => vec![one],
    };
    names
        .iter()
        .map(|v| {
            let name = v.as_str().ok_or_else(bad)?;
            let (source, series) = match name.split_once('.') {
                Some((source, series)) => (source, Some(series)),
                None => (name, None),
            };
            if source.is_empty() || series == Some("") {
                return Err(bad());
            }
            if !sources.iter().any(|s| s.name == source) {
                return err(format!("source '{source}' is not declared in 'sources'"));
            }
            Ok(SourceRef { source: source.to_string(), series: series.map(str::to_string) })
        })
        .collect()
}

fn build_kind(
    r: RawSection,
    sources: &[Source],
    resolve: &impl Fn(PathBuf) -> PathBuf,
) -> Result<Kind, ConfigError> {
    let text_keys = [
        ("path", r.path.is_some()),
        ("text", r.text.is_some()),
        ("font", r.font.is_some()),
        ("size", r.size.is_some()),
        ("color", r.color.is_some()),
        ("visual", r.visual.is_some()),
        ("sample-rate", r.sample_rate.is_some()),
    ];
    let raw_type = match (r.kind, r.plugin.clone()) {
        (Some(kind), None) => kind,
        (None, Some(plugin)) => {
            if let Some((key, _)) = text_keys.iter().find(|(_, set)| *set) {
                return err(format!("'{key}' does not apply to a plugin section; plugin settings go in 'config'"));
            }
            return Ok(Kind::Plugin(PluginSection {
                plugin: plugin_name(plugin)?,
                config: config_block(r.config)?,
                sources: source_refs(r.source, sources)?,
            }));
        }
        (Some(_), Some(_)) => return err("'type' and 'plugin' cannot both be set"),
        (None, None) => return err("either 'type' or 'plugin' is required"),
    };
    if r.config.is_some() {
        return err("'config' only applies to a plugin section");
    }
    let source = match &r.source {
        None => None,
        Some(v) => match v.as_str() {
            Some(s) => Some(s.to_string()),
            None => return err("'source' must be a name"),
        },
    };

    // Which keys each type takes, besides the text trio (font, size, color),
    // which every type but `image` takes.
    let (type_name, extra): (&str, &[&str]) = match raw_type {
        RawType::Image => ("image", &["path"]),
        RawType::Textlabel => ("textlabel", &["text"]),
        RawType::Graph => ("graph", &["source", "sample-rate"]),
        RawType::Data => ("data", &["visual", "source", "sample-rate"]),
    };
    let text_ok = raw_type != RawType::Image;
    for (field, set) in text_keys.into_iter().chain([("source", source.is_some())]) {
        let is_text = matches!(field, "font" | "size" | "color");
        if set && !extra.contains(&field) && !(is_text && text_ok) {
            return err(format!("'{field}' does not apply to type '{type_name}'"));
        }
    }

    match raw_type {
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
            source,
            sample_rate: interval("sample-rate", r.sample_rate)?,
            style: text_spec(&r)?,
        }),
        RawType::Data => {
            let Some(visual) = r.visual else {
                return err("'visual' is required for type 'data'");
            };
            Ok(Kind::Data(Data {
                visual,
                sample_rate: interval("sample-rate", r.sample_rate)?,
                source,
                text_style: text_spec(&r)?,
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
        type: textlabel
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
        let Kind::TextLabel { text, style } = &main.sections[1].kind else { panic!() };
        assert_eq!(text, "Edit");
        assert_eq!(*style, TextSpec { font: None, size: None, color: Some(Rgb(255, 136, 0)) });
        let Kind::Data(d) = &main.sections[2].kind else { panic!() };
        assert_eq!(d.visual, Visual::HistogramSmooth);
        assert_eq!(d.sample_rate, Duration::from_millis(2500));
        assert_eq!(d.text_style.size, Some(20));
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
             \x20     - {name: g, width: 50, type: graph}\n\
             \x20     - {name: d, width: 50, type: data, visual: text, source: s}\n",
        )
        .unwrap();
        assert_eq!(c.warnings().len(), 2, "{:?}", c.warnings());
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
        assert!(err_of(&sec("type: image, path: a.png, color: red")).contains("'color' does not apply to type 'image'"));
        assert!(err_of(&sec("type: textlabel, text: t, path: a.png")).contains("'path' does not apply to type 'textlabel'"));
        // Buttons are plugins now.
        assert!(err_of(&sec("type: button")).contains("unknown variant `button`"));
        assert!(err_of(&sec("type: textlabel, text: t, style: win95")).contains("unknown field `style`"));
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

    const PLUGINS: &str = r##"
sources:
  cpu:
    plugin: cpu-load
    update-interval: 1
  net:
    plugin: network-throughput
screens:
  main:
    sections:
      - name: go
        width: 160
        plugin: winbuttons
        config:
          target: notepad.exe
          color: "#f80"
      - name: graph
        width: 320
        plugin: histogram
        source: cpu.total
      - name: both
        width: 160
        plugin: spectrum
        source: [cpu, net.up.fast]
"##;

    #[test]
    fn plugin_sections_and_sources_parse() {
        let c = parse(PLUGINS).unwrap();
        let sources: Vec<_> = c.sources.iter().map(|s| (s.name.as_str(), s.update_interval)).collect();
        assert_eq!(sources, [("cpu", Duration::from_secs(1)), ("net", Duration::from_secs(5))]);
        assert_eq!(c.sources[0].config, "");
        let plugin = |i: usize| match &c.screens[0].sections[i].kind {
            Kind::Plugin(p) => p.clone(),
            other => panic!("{other:?}"),
        };
        // The block reaches the plugin with its meaning intact.
        let block: Value = serde_yaml_ng::from_str(&plugin(0).config).unwrap();
        assert_eq!(block["target"].as_str(), Some("notepad.exe"));
        assert_eq!(block["color"].as_str(), Some("#f80"));
        assert!(plugin(0).sources.is_empty());
        let r = |source: &str, series: Option<&str>| SourceRef { source: source.into(), series: series.map(Into::into) };
        assert_eq!(plugin(1).sources, [r("cpu", Some("total"))]);
        assert_eq!(plugin(2).sources, [r("cpu", None), r("net", Some("up.fast"))]);
        assert_eq!(c.warnings(), ["data sources are not run yet"]);
    }

    #[test]
    fn plugin_sections_and_sources_are_validated() {
        let sec = |body: &str| {
            format!("sources:\n  cpu: {{plugin: p}}\nscreens:\n  a:\n    sections:\n      - {{name: x, width: 50, {body}}}\n")
        };
        let check = |body: &str, want: &str| {
            let e = err_of(&sec(body));
            assert!(e.contains(want), "{body}: {e}");
        };
        assert!(parse(&sec("plugin: p, config: ~")).is_ok());
        check("config: {a: 1}", "either 'type' or 'plugin'");
        check("plugin: p, type: textlabel, text: t", "cannot both be set");
        check("plugin: ''", "'plugin' must not be empty");
        check("plugin: p, text: hi", "'text' does not apply to a plugin section");
        check("plugin: p, source: gpu", "source 'gpu' is not declared");
        check("plugin: p, source: []", "'source' must be a name");
        check("plugin: p, source: 5", "'source' must be a name");
        check("plugin: p, source: cpu.", "'source' must be a name");
        check("type: textlabel, text: t, config: {a: 1}", "'config' only applies");
        check("type: textlabel, text: t, source: cpu", "'source' does not apply");
        check("type: graph, source: [cpu]", "'source' must be a name");

        let source = |body: &str| format!("sources:\n  {body}\nscreens:\n  a:\n    sections: [{{name: x, width: 50, type: graph}}]\n");
        let check = |body: &str, want: &str| {
            let e = err_of(&source(body));
            assert!(e.contains(want), "{body}: {e}");
        };
        check("a.b: {plugin: p}", "cannot contain a dot");
        check("a: {}", "plugin");
        check("a: {plugin: ''}", "'plugin' must not be empty");
        check("a: {plugin: p, update-interval: 0.05}", "update-interval 0.05");
        check("a: {plugin: p, sample-rate: 1}", "sample-rate");
        check("a: {plugin: p}\n  a: {plugin: q}", "duplicate source 'a'");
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
