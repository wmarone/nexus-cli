//! The `--config` YAML file: parsing and validation.
//!
//! Parsing goes in two steps. serde reads the file into permissive `Raw*`
//! structs (unknown keys are rejected), then `validate` turns those into the
//! typed `Config`, checking which fields each section type accepts and
//! reporting problems as `screen 'x', section 'y': ...`.
//!
//! A section holds one item, or a `stack` of items top to bottom. An item has
//! either a `type`, drawn by this application, or a `plugin`. Data sources for
//! plugins are declared in the top-level `sources` block.

use std::fmt;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::time::Duration;

use nexus_rs::screen::{NEXUS_HEIGHT, NEXUS_WIDTH};
use serde::Deserialize;
use serde::de::{self, MapAccess, Visitor};
use serde_yaml_ng::Value;

use crate::framebuffer::Rgb;

pub const MIN_SECTION_WIDTH: u32 = 10;
pub const MAX_WIDTH: u32 = NEXUS_WIDTH as u32;
/// Every section's height.
pub const HEIGHT: u32 = NEXUS_HEIGHT as u32;
/// The shortest item in a stack, and the most items one may hold.
pub const MIN_ITEM_HEIGHT: u32 = 10;
pub const MAX_STACK: usize = 4;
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
    /// One item filling the section, or the entries of a stack, top to bottom.
    pub items: Vec<Item>,
    /// Written with `stack`, even if it holds a single entry.
    pub stacked: bool,
}

/// Something shown in a section, across its whole width.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    /// Rows from the top of the display.
    pub top: u32,
    pub height: u32,
    pub kind: Kind,
}

/// Where an item is in the config.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ItemId {
    pub screen: usize,
    pub section: usize,
    pub item: usize,
}

/// Where a stack puts the rows its entries do not use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Spacing {
    /// Between the entries.
    Just,
    /// Split above and below them.
    #[default]
    Margin,
    /// Below them.
    Top,
    /// Above them.
    Bottom,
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
    Plugin(PluginItem),
}

/// An item drawn (and, if interactive, touched) by a plugin.
#[derive(Debug, Clone, PartialEq)]
pub struct PluginItem {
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
    pub series: Option<String>,
}

/// An entry of the `sources` block.
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    pub name: String,
    pub plugin: String,
    pub update_interval: Duration,
    /// As [`PluginItem::config`].
    pub config: String,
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
}

/// Every key a section or a stack entry may carry. Which ones are legal
/// depends on where it is, and on `type` or `plugin`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSection {
    // Sections only.
    name: Option<String>,
    width: Option<u32>,
    stack: Option<Vec<RawSection>>,
    spacing: Option<Spacing>,
    // Stack entries only.
    height: Option<u32>,
    // Whatever is shown.
    #[serde(rename = "type")]
    kind: Option<RawType>,
    plugin: Option<String>,
    config: Option<Value>,
    path: Option<PathBuf>,
    text: Option<String>,
    font: Option<String>,
    size: Option<u32>,
    color: Option<String>,
    /// A name or a list of names.
    source: Option<Value>,
}

impl RawSection {
    /// The keys, of those that say what is shown, which are set.
    fn content_keys(&self) -> impl Iterator<Item = &'static str> {
        [
            ("type", self.kind.is_some()),
            ("plugin", self.plugin.is_some()),
            ("config", self.config.is_some()),
            ("path", self.path.is_some()),
            ("text", self.text.is_some()),
            ("font", self.font.is_some()),
            ("size", self.size.is_some()),
            ("color", self.color.is_some()),
            ("source", self.source.is_some()),
        ]
        .into_iter()
        .filter_map(|(key, set)| set.then_some(key))
    }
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
                for item in &sec.items {
                    let Kind::Image { path } = &item.kind else { continue };
                    v.push((format!("screen '{}', section '{}'", s.name, sec.name), path.as_path()));
                }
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
            let number = i + 1;
            let section_name = r.name.clone().unwrap_or_default();
            if section_name.trim().is_empty() {
                return err(format!("screen '{name}', section {number}: 'name' is required and must not be empty"));
            }
            let at = format!("screen '{name}', section {number} ('{section_name}')");
            if sections.iter().any(|s| s.name == section_name) {
                return err(format!("{at}: duplicate section name in this screen"));
            }
            let Some(width) = r.width else {
                return err(format!("{at}: 'width' is required"));
            };
            if !(MIN_SECTION_WIDTH..=MAX_WIDTH).contains(&width) {
                return err(format!("{at}: width {width} is outside {MIN_SECTION_WIDTH}..={MAX_WIDTH}"));
            }
            total += width;
            if r.height.is_some() {
                return err(format!("{at}: 'height' only applies to a stack entry"));
            }
            let stacked = r.stack.is_some();
            let items = build_items(r, &sources, &resolve).map_err(|e| {
                // A stack entry's message continues from the section's.
                let separator = if e.0.starts_with("item ") { ", " } else { ": " };
                ConfigError(format!("{at}{separator}{}", e.0))
            })?;
            sections.push(Section { name: section_name, width, items, stacked });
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

/// The top row of each stack entry, given their heights, which total no more
/// than [`HEIGHT`].
fn stack_tops(heights: &[u32], spacing: Spacing) -> Vec<u32> {
    let spare = HEIGHT - heights.iter().sum::<u32>();
    let gaps = heights.len().saturating_sub(1) as u32;
    let justified = spacing == Spacing::Just && gaps > 0;
    let mut y = match spacing {
        _ if justified => 0,
        Spacing::Margin | Spacing::Just => spare / 2,
        Spacing::Top => 0,
        Spacing::Bottom => spare,
    };
    heights
        .iter()
        .zip(0u32..)
        .map(|(&height, i)| {
            let top = y;
            y += height;
            if justified && i < gaps {
                // What does not divide evenly goes to the lowest gaps.
                y += spare / gaps + u32::from(i >= gaps - spare % gaps);
            }
            top
        })
        .collect()
}

/// What a section shows: itself as one item, or its stack.
fn build_items(
    mut r: RawSection,
    sources: &[Source],
    resolve: &impl Fn(PathBuf) -> PathBuf,
) -> Result<Vec<Item>, ConfigError> {
    let Some(entries) = r.stack.take() else {
        if r.spacing.is_some() {
            return err("'spacing' only applies to a stack");
        }
        return Ok(vec![Item { top: 0, height: HEIGHT, kind: build_kind(r, sources, resolve)? }]);
    };
    if let Some(key) = r.content_keys().next() {
        return err(format!("'{key}' goes in the stack's entries, not beside 'stack'"));
    }
    if !(1..=MAX_STACK).contains(&entries.len()) {
        return err(format!("'stack' must hold 1 to {MAX_STACK} entries, not {}", entries.len()));
    }
    let mut built = Vec::new();
    for (i, entry) in entries.into_iter().enumerate() {
        let item = build_entry(entry, sources, resolve)
            .map_err(|e| ConfigError(format!("item {}: {}", i + 1, e.0)))?;
        built.push(item);
    }
    let heights: Vec<u32> = built.iter().map(|(height, _)| *height).collect();
    let total: u32 = heights.iter().sum();
    if total > HEIGHT {
        return err(format!("the stack's heights total {total} px, more than the {HEIGHT} px available"));
    }
    let tops = stack_tops(&heights, r.spacing.unwrap_or_default());
    Ok(tops.into_iter().zip(built).map(|(top, (height, kind))| Item { top, height, kind }).collect())
}

/// One entry of a stack: its height and what it shows.
fn build_entry(
    r: RawSection,
    sources: &[Source],
    resolve: &impl Fn(PathBuf) -> PathBuf,
) -> Result<(u32, Kind), ConfigError> {
    let section_keys = [
        ("name", r.name.is_some()),
        ("width", r.width.is_some()),
        ("stack", r.stack.is_some()),
        ("spacing", r.spacing.is_some()),
    ];
    if let Some((key, _)) = section_keys.iter().find(|(_, set)| *set) {
        return err(format!("'{key}' does not apply to a stack entry"));
    }
    let Some(height) = r.height else {
        return err("'height' is required for a stack entry");
    };
    if !(MIN_ITEM_HEIGHT..=HEIGHT).contains(&height) {
        return err(format!("height {height} is outside {MIN_ITEM_HEIGHT}..={HEIGHT}"));
    }
    Ok((height, build_kind(r, sources, resolve)?))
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

/// A plugin's `source`: one name or a list, each naming a declared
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
    let raw_type = match (r.kind, r.plugin.clone()) {
        (Some(kind), None) => kind,
        (None, Some(plugin)) => {
            let own = ["plugin", "config", "source"];
            if let Some(key) = r.content_keys().find(|key| !own.contains(key)) {
                return err(format!("'{key}' does not apply to a plugin; plugin settings go in 'config'"));
            }
            return Ok(Kind::Plugin(PluginItem {
                plugin: plugin_name(plugin)?,
                config: config_block(r.config)?,
                sources: source_refs(r.source, sources)?,
            }));
        }
        (Some(_), Some(_)) => return err("'type' and 'plugin' cannot both be set"),
        (None, None) => return err("either 'type' or 'plugin' is required"),
    };
    if r.config.is_some() {
        return err("'config' only applies to a plugin");
    }

    let (type_name, keys): (&str, &[&str]) = match raw_type {
        RawType::Image => ("image", &["type", "path"]),
        RawType::Textlabel => ("textlabel", &["type", "text", "font", "size", "color"]),
    };
    if let Some(key) = r.content_keys().find(|key| !keys.contains(key)) {
        return err(format!("'{key}' does not apply to type '{type_name}'"));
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

    /// The item of a section that has no stack.
    fn only(s: &Section) -> &Kind {
        assert!(!s.stacked && s.items.len() == 1, "{s:?}");
        assert_eq!((s.items[0].top, s.items[0].height), (0, 48));
        &s.items[0].kind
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
        type: textlabel
        text: load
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
        assert_eq!(*only(&main.sections[0]), Kind::Image { path: PathBuf::from("/base/pics/a.png") });
        let Kind::TextLabel { text, style } = only(&main.sections[1]) else { panic!() };
        assert_eq!(text, "Edit");
        assert_eq!(*style, TextSpec { font: None, size: None, color: Some(Rgb(255, 136, 0)) });
        let Kind::TextLabel { style, .. } = only(&main.sections[2]) else { panic!() };
        assert_eq!(style.size, Some(20));
    }

    #[test]
    fn text_defaults_stay_unset() {
        let c = parse("screens:\n  a:\n    sections:\n      - {name: t, width: 50, type: textlabel, text: hi}\n")
            .unwrap();
        let Kind::TextLabel { style, .. } = only(&c.screens[0].sections[0]) else { panic!() };
        assert_eq!(*style, TextSpec::default());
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
            "screens:\n  a:\n    sections: [{name: x, width: 50, plugin: p}]\n  a:\n    sections: [{name: x, width: 50, plugin: p}]\n",
        );
        assert!(e.contains("duplicate"), "{e}");
    }

    #[test]
    fn width_limits() {
        let one = |w: u32| format!("screens:\n  a:\n    sections: [{{name: x, width: {w}, plugin: p}}]\n");
        assert!(parse(&one(10)).is_ok());
        assert!(parse(&one(640)).is_ok());
        assert!(err_of(&one(9)).contains("width 9"));
        assert!(err_of(&one(641)).contains("width 641"));
        let sum = "screens:\n  a:\n    sections:\n      - {name: x, width: 320, plugin: p}\n      - {name: y, width: 321, plugin: p}\n";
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
        // Graphs and data displays are visual plugins now.
        assert!(err_of(&sec("type: data")).contains("unknown variant `data`"));
        assert!(err_of(&sec("type: graph")).contains("unknown variant `graph`"));
        assert!(err_of(&sec("type: textlabel, text: t, sample-rate: 1")).contains("unknown field `sample-rate`"));
        assert!(err_of(&sec("type: image, path: a.png, color: red")).contains("'color' does not apply to type 'image'"));
        assert!(err_of(&sec("type: textlabel, text: t, path: a.png")).contains("'path' does not apply to type 'textlabel'"));
        // Buttons are plugins now.
        assert!(err_of(&sec("type: button")).contains("unknown variant `button`"));
        assert!(err_of(&sec("type: textlabel, text: t, style: win95")).contains("unknown field `style`"));
        assert!(err_of(&sec("type: nonsense")).contains("nonsense"));
        assert!(err_of(&sec("plugin: p, colour: red")).contains("colour"));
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
        assert!(err_of("screens:\n  a:\n    sections: [{name: x, width: 50, plugin: p}, {name: x, width: 50, plugin: p}]\n").contains("duplicate section name"));
        assert!(err_of("general: {}\n").contains("screens"));
        assert!(err_of("bogus: 1\nscreens: {}\n").contains("bogus"));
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
        let plugin = |i: usize| match only(&c.screens[0].sections[i]) {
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
        check("plugin: p, text: hi", "'text' does not apply to a plugin");
        check("plugin: p, source: gpu", "source 'gpu' is not declared");
        check("plugin: p, source: []", "'source' must be a name");
        check("plugin: p, height: 10", "'height' only applies to a stack entry");
        check("plugin: p, spacing: top", "'spacing' only applies to a stack");
        check("plugin: p, source: 5", "'source' must be a name");
        check("plugin: p, source: cpu.", "'source' must be a name");
        check("type: textlabel, text: t, config: {a: 1}", "'config' only applies");
        check("type: textlabel, text: t, source: cpu", "'source' does not apply");

        let source = |body: &str| format!("sources:\n  {body}\nscreens:\n  a:\n    sections: [{{name: x, width: 50, plugin: p}}]\n");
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
    fn stacks_are_placed_to_the_pixel() {
        use Spacing::*;
        let cases: &[(&[u32], Spacing, &[u32])] = &[
            // The design's table: 8 spare rows, then 13.
            (&[10, 10, 10, 10], Just, &[0, 12, 25, 38]),
            (&[10, 10, 10, 10], Margin, &[4, 14, 24, 34]),
            (&[20, 15], Just, &[0, 33]),
            (&[20, 15], Margin, &[6, 26]),
            (&[20, 15], Top, &[0, 20]),
            (&[20, 15], Bottom, &[13, 33]),
            // One entry has no gaps to justify.
            (&[11], Just, &[18]),
            (&[24, 24], Just, &[0, 24]),
            (&[24, 24], Bottom, &[0, 24]),
        ];
        for &(heights, spacing, tops) in cases {
            assert_eq!(stack_tops(heights, spacing), tops, "{heights:?} {spacing:?}");
        }
        // Whatever the heights, `just` reaches both edges without overlap.
        for a in 10..=18 {
            for b in 10..=19 {
                let tops = stack_tops(&[a, b, 11], Just);
                assert_eq!((tops[0], tops[2] + 11), (0, 48), "{a} {b}");
                assert!(tops[1] >= a && tops[2] >= tops[1] + b);
            }
        }
    }

    #[test]
    fn stacks_parse() {
        let c = parse(
            "sources:\n  net: {plugin: n}\n\
             screens:\n  a:\n    sections:\n\
             \x20     - name: network\n\
             \x20       width: 320\n\
             \x20       spacing: just\n\
             \x20       stack:\n\
             \x20         - {plugin: histogram, source: net.up, height: 20}\n\
             \x20         - {type: textlabel, text: down, height: 10}\n\
             \x20         - {type: image, path: a.png, height: 12}\n\
             \x20     - {name: centred, width: 20, stack: [{plugin: p, height: 20}]}\n",
        )
        .unwrap();
        let s = &c.screens[0].sections[0];
        assert!(s.stacked);
        let placed: Vec<_> = s.items.iter().map(|i| (i.top, i.height)).collect();
        assert_eq!(placed, [(0, 20), (23, 10), (36, 12)]);
        assert!(matches!(&s.items[0].kind, Kind::Plugin(p) if p.sources.len() == 1));
        assert_eq!(s.items[2].kind, Kind::Image { path: PathBuf::from("/base/a.png") });
        let one = &c.screens[0].sections[1];
        assert!(one.stacked);
        assert_eq!((one.items[0].top, one.items[0].height), (14, 20), "margin by default");
        assert_eq!(c.image_paths().len(), 1);
    }

    #[test]
    fn stacks_are_validated() {
        let check = |body: &str, want: &str| {
            let e = err_of(&format!("screens:\n  a:\n    sections:\n      - {{name: x, width: 50, {body}}}\n"));
            assert!(e.contains("section 1 ('x')") && e.contains(want), "{body}: {e}");
        };
        let entry = "{plugin: p, height: 10}";
        check("stack: []", "1 to 4 entries, not 0");
        check(&format!("stack: [{}]", [entry; 5].join(", ")), "1 to 4 entries, not 5");
        check("stack: [{plugin: p}]", "item 1: 'height' is required");
        check(&format!("stack: [{entry}, {{plugin: p, height: 9}}]"), "('x'), item 2: height 9 is outside 10..=48");
        check("stack: [{plugin: p, height: 49}]", "height 49");
        check("stack: [{plugin: p, height: 25}, {plugin: p, height: 24}]", "total 49 px");
        check(&format!("plugin: p, stack: [{entry}]"), "'plugin' goes in the stack's entries");
        check(&format!("color: red, stack: [{entry}]"), "'color' goes in the stack's entries");
        // Caught while reading, so the message gives the place its own way.
        let e = err_of(&format!("screens:\n  a:\n    sections: [{{name: x, width: 50, spacing: middle, stack: [{entry}]}}]\n"));
        assert!(e.contains("sections[0].spacing") && e.contains("middle"), "{e}");
        for key in ["name: n", "width: 20", "spacing: top", "stack: []"] {
            let name = key.split(':').next().unwrap();
            let body = format!("stack: [{{plugin: p, height: 10, {key}}}]");
            check(&body, &format!("'{name}' does not apply to a stack entry"));
        }
        check("stack: [{height: 10}]", "item 1: either 'type' or 'plugin'");
    }

    #[test]
    fn sections_need_a_name_and_a_width() {
        let one = |body: &str| format!("screens:\n  a:\n    sections: [{{{body}}}]\n");
        assert!(err_of(&one("width: 50, plugin: p")).contains("section 1: 'name' is required"));
        assert!(err_of(&one("name: x, plugin: p")).contains("'width' is required"));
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
