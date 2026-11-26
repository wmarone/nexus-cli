//! Plugin libraries: finding them, checking them, and keeping a registry of
//! the plugins they offer. The interface is the `nexus-plugin-api` crate.
//!
//! Nothing here stops the application. Each problem is recorded, and
//! everything else carries on.

use std::error::Error as _;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use libloading::Library;
use nexus_plugin_api::{
    GET_CAPABILITIES_SYMBOL, GET_VERSION_SYMBOL, GetCapabilities, GetVersion, INTERFACE_VERSION,
    PluginDescriptor, PluginKind, PluginVTable, Str, Version,
};

use crate::config::{Config, Kind, Screen, Section};

/// The folder next to the executable that holds plugin libraries.
const DIR_NAME: &str = "plugins";

/// A plugin that can be used.
pub struct Plugin {
    pub name: String,
    pub kind: PluginKind,
    /// The library's own version. Informational.
    pub version: Version,
    /// File name of the library that provides it.
    pub library: String,
    /// The plugin's functions, copied from the library.
    pub vtable: PluginVTable,
}

/// A part of the config that needs a plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    Section {
        screen: String,
        section: String,
        /// The entry of a stack, counted from 1.
        item: Option<usize>,
    },
    Source(String),
}

impl Place {
    /// Item `index` of a section.
    pub fn item(screen: &Screen, section: &Section, index: usize) -> Place {
        Place::Section {
            screen: screen.name.clone(),
            section: section.name.clone(),
            item: section.stacked.then_some(index + 1),
        }
    }
}

/// A part of the config whose plugin cannot be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flag {
    pub place: Place,
    pub plugin: String,
    pub reason: String,
}

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Place::Section { screen, section, item } => {
                write!(f, "screen '{screen}', section '{section}'")?;
                item.map_or(Ok(()), |n| write!(f, ", item {n}"))
            }
            Place::Source(name) => write!(f, "source '{name}'"),
        }
    }
}

impl fmt::Display for Flag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: plugin '{}': {}", self.place, self.plugin, self.reason)
    }
}

/// The plugins that loaded, and what went wrong with the rest.
#[derive(Default)]
pub struct Registry {
    /// The folder that was searched.
    dir: PathBuf,
    /// In load order. Names are unique.
    plugins: Vec<Plugin>,
    problems: Vec<String>,
}

impl Registry {
    /// Load every library in the `plugins` folder next to the executable.
    pub fn beside_executable() -> Registry {
        match std::env::current_exe() {
            Ok(exe) => Registry::load(&exe.with_file_name(DIR_NAME)),
            Err(e) => Registry {
                problems: vec![format!("cannot find the '{DIR_NAME}' folder: {e}")],
                ..Registry::default()
            },
        }
    }

    /// Load every library in `dir`, in order of file name. A folder that does
    /// not exist simply holds no plugins.
    pub fn load(dir: &Path) -> Registry {
        // Windows needs a full path to search the library's own folder.
        let dir = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
        let mut registry = Registry { dir: dir.clone(), ..Registry::default() };
        match library_files(&dir) {
            Ok(files) => files.iter().for_each(|path| registry.load_library(path)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => registry.problems.push(format!("cannot read {}: {e}", dir.display())),
        }
        registry
    }

    pub fn plugins(&self) -> &[Plugin] {
        &self.plugins
    }

    /// Libraries and plugins that were rejected, and why.
    pub fn problems(&self) -> &[String] {
        &self.problems
    }

    pub fn get(&self, name: &str) -> Option<&Plugin> {
        self.plugins.iter().find(|p| p.name == name)
    }

    /// The sources and items of `cfg` whose plugins cannot be used: not
    /// loaded, the wrong kind, or drawing from a source that is flagged.
    pub fn check(&self, cfg: &Config) -> Vec<Flag> {
        let not_loaded = || format!("not loaded from {}", self.dir.display());
        let mut flags = Vec::new();
        let mut bad_sources = Vec::new();
        for source in &cfg.sources {
            let reason = match self.get(&source.plugin) {
                None => not_loaded(),
                Some(p) if p.kind == PluginKind::DATA_SOURCE => continue,
                Some(p) => format!("is a {}, not a data source", kind_name(p.kind)),
            };
            bad_sources.push(source.name.as_str());
            flags.push(Flag { place: Place::Source(source.name.clone()), plugin: source.plugin.clone(), reason });
        }
        for screen in &cfg.screens {
            for section in &screen.sections {
                for (index, item) in section.items.iter().enumerate() {
                    let Kind::Plugin(wanted) = &item.kind else { continue };
                    let reason = match self.get(&wanted.plugin) {
                        None => not_loaded(),
                        Some(p) if p.kind == PluginKind::DATA_SOURCE => {
                            "is a data source, which cannot be shown in a section".to_string()
                        }
                        Some(p) if p.kind != PluginKind::VISUAL && section.stacked => {
                            format!("is a {}, which cannot be stacked", kind_name(p.kind))
                        }
                        Some(p) if p.kind != PluginKind::VISUAL && !wanted.sources.is_empty() => {
                            format!("is a {}, which takes no 'source'", kind_name(p.kind))
                        }
                        Some(_) => {
                            let bad = wanted.sources.iter().find(|r| bad_sources.contains(&r.source.as_str()));
                            match bad {
                                Some(r) => format!("its data source '{}' is unavailable", r.source),
                                None => continue,
                            }
                        }
                    };
                    let place = Place::item(screen, section, index);
                    flags.push(Flag { place, plugin: wanted.plugin.clone(), reason });
                }
            }
        }
        flags
    }

    fn problem(&mut self, library: &str, message: impl fmt::Display) {
        self.problems.push(format!("{library}: {message}"));
    }

    fn load_library(&mut self, path: &Path) {
        let file = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        // SAFETY: plugins are trusted code; loading one runs its initialisers.
        let library: &'static Library = match unsafe { open(path) } {
            // Never unloaded, even if rejected: we keep pointers into it, and
            // it may have started threads.
            Ok(library) => Box::leak(Box::new(library)),
            Err(e) => return self.problem(&file, format!("cannot load: {}", describe(&e))),
        };
        // SAFETY: the symbol types are the ones the interface defines.
        let symbols = unsafe {
            library.get::<GetVersion>(GET_VERSION_SYMBOL.as_bytes()).and_then(|version| {
                let capabilities = library.get::<GetCapabilities>(GET_CAPABILITIES_SYMBOL.as_bytes())?;
                Ok((*version, *capabilities))
            })
        };
        match symbols {
            // SAFETY: a library exporting these symbols follows the interface.
            Ok((version, capabilities)) => unsafe { self.register(&file, version, capabilities) },
            Err(e) => self.problem(&file, format!("not a plugin library: {}", describe(&e))),
        }
    }

    /// Check a library's version, then add its plugins.
    ///
    /// # Safety
    /// The functions, and what they return, must follow the plugin interface.
    unsafe fn register(&mut self, library: &str, get_version: GetVersion, get_capabilities: GetCapabilities) {
        // SAFETY: guaranteed by the caller.
        let versions = unsafe { get_version() };
        if !compatible(versions.interface) {
            return self.problem(
                library,
                format!(
                    "incompatible: built for plugin interface {}, this application uses {}",
                    dotted(versions.interface),
                    dotted(INTERFACE_VERSION)
                ),
            );
        }
        // SAFETY: guaranteed by the caller; the version has been checked.
        let list = unsafe { get_capabilities() };
        if list.len == 0 || list.ptr.is_null() {
            return self.problem(library, "offers no plugins");
        }
        // SAFETY: guaranteed by the caller.
        for descriptor in unsafe { std::slice::from_raw_parts(list.ptr, list.len) } {
            // SAFETY: guaranteed by the caller.
            unsafe { self.add(library, versions.plugin, descriptor) };
        }
    }

    /// Add one plugin, unless it is unusable or its name is taken.
    ///
    /// # Safety
    /// The descriptor's pointers must be valid, as the interface requires.
    pub(crate) unsafe fn add(&mut self, library: &str, version: Version, descriptor: &PluginDescriptor) {
        // SAFETY: guaranteed by the caller.
        let (name, vtable) = match unsafe { checked(descriptor) } {
            Ok(ok) => ok,
            Err(e) => return self.problem(library, e),
        };
        if let Some(first) = self.get(&name) {
            let message = format!("plugin '{name}' rejected: already provided by {}", first.library);
            return self.problem(library, message);
        }
        self.plugins.push(Plugin { name, kind: descriptor.kind, version, library: library.to_string(), vtable });
    }
}

/// The libraries in `dir`, in the order they are loaded.
fn library_files(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        let named_as_one = path.extension().is_some_and(|e| e.eq_ignore_ascii_case(std::env::consts::DLL_EXTENSION));
        if named_as_one && !path.is_dir() {
            files.push(path);
        }
    }
    files.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    Ok(files)
}

/// Dependencies are searched for in the library's own folder and the standard
/// system places, not the current directory or `PATH`.
#[cfg(windows)]
unsafe fn open(path: &Path) -> Result<Library, libloading::Error> {
    use libloading::os::windows::{self, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR};
    // SAFETY: guaranteed by the caller.
    let library = unsafe {
        windows::Library::load_with_flags(path, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS | LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR)
    };
    library.map(Library::from)
}

/// Every symbol is resolved now, so a missing one is reported here instead of
/// ending the process at the first call that needs it.
#[cfg(unix)]
unsafe fn open(path: &Path) -> Result<Library, libloading::Error> {
    use libloading::os::unix::{self, RTLD_LOCAL, RTLD_NOW};
    // SAFETY: guaranteed by the caller.
    unsafe { unix::Library::open(Some(path), RTLD_NOW | RTLD_LOCAL) }.map(Library::from)
}

/// The loader's message with the operating system's reason.
fn describe(e: &libloading::Error) -> String {
    match e.source() {
        Some(reason) => format!("{e}: {reason}"),
        None => e.to_string(),
    }
}

/// A change in A or B of `[0, A, B, C]` breaks compatibility.
fn compatible(theirs: Version) -> bool {
    theirs[..3] == INTERFACE_VERSION[..3]
}

fn dotted([_, a, b, c]: Version) -> String {
    format!("{a}.{b}.{c}")
}

pub fn kind_name(kind: PluginKind) -> &'static str {
    match kind {
        PluginKind::BUTTON => "button",
        PluginKind::SCROLL_BAR => "scroll bar",
        PluginKind::DATA_SOURCE => "data source",
        PluginKind::VISUAL => "visual",
        _ => "plugin of unknown kind",
    }
}

/// The name and function table of a usable plugin, or why it is not usable.
///
/// # Safety
/// The descriptor's pointers must be valid, as the interface requires.
unsafe fn checked(d: &PluginDescriptor) -> Result<(String, PluginVTable), String> {
    // SAFETY: guaranteed by the caller.
    let name = unsafe { text(d.name) }
        .filter(|n| !n.is_empty())
        .ok_or("a plugin was rejected: its name is empty or not UTF-8")?;
    let reject = |why: String| format!("plugin '{name}' rejected: {why}");
    let known = [PluginKind::BUTTON, PluginKind::SCROLL_BAR, PluginKind::DATA_SOURCE, PluginKind::VISUAL];
    if !known.contains(&d.kind) {
        return Err(reject(format!("unknown kind {}", d.kind.0)));
    }
    // SAFETY: guaranteed by the caller. An interface revision that appends to
    // the table must check the library's version before reading that far.
    let Some(table) = (unsafe { d.vtable.as_ref() }) else {
        return Err(reject("it has no function table".to_string()));
    };
    let missing = missing_functions(d.kind, table);
    if !missing.is_empty() {
        return Err(reject(format!("a {} needs {}", kind_name(d.kind), missing.join(", "))));
    }
    Ok((name, *table))
}

/// The functions `kind` requires that `t` does not have.
fn missing_functions(kind: PluginKind, t: &PluginVTable) -> Vec<&'static str> {
    let source = kind == PluginKind::DATA_SOURCE;
    let interactive = kind == PluginKind::BUTTON || kind == PluginKind::SCROLL_BAR;
    [
        ("get_config", true, t.get_config.is_some()),
        ("init", true, t.init.is_some()),
        ("set_config", true, t.set_config.is_some()),
        ("get_series", source, t.get_series.is_some()),
        ("start", true, t.start.is_some()),
        ("shutdown", true, t.shutdown.is_some()),
        ("poll", source, t.poll.is_some()),
        ("touch", interactive, t.touch.is_some()),
        ("render", !source, t.render.is_some()),
    ]
    .into_iter()
    .filter(|&(_, required, present)| required && !present)
    .map(|(name, ..)| name)
    .collect()
}

/// # Safety
/// A non-empty `s` must be valid for reads.
unsafe fn text(s: Str) -> Option<String> {
    if s.len == 0 {
        return Some(String::new());
    }
    if s.ptr.is_null() {
        return None;
    }
    // SAFETY: guaranteed by the caller.
    let bytes = unsafe { std::slice::from_raw_parts(s.ptr, s.len) };
    std::str::from_utf8(bytes).ok().map(str::to_string)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use nexus_plugin_api::{
        ErrorBuffer, Host, Instance, InstanceConfig, RenderInput, RenderOutput, Series, SeriesInfo, Slice, Status,
        TouchEvent, Versions,
    };

    use super::*;

    // Stand-ins that are never called: only their presence is checked.
    unsafe extern "C" fn get_config(_: Str) -> Str {
        str_of("")
    }
    unsafe extern "C" fn init(_: Str, _: *const Host, _: *mut *mut Instance, _: *mut ErrorBuffer) -> Status {
        Status::ERROR
    }
    unsafe extern "C" fn set_config(_: *mut Instance, _: *const InstanceConfig, _: *mut ErrorBuffer) -> Status {
        Status::ERROR
    }
    unsafe extern "C" fn get_series(_: *mut Instance, _: *mut Slice<SeriesInfo>, _: *mut ErrorBuffer) -> Status {
        Status::ERROR
    }
    unsafe extern "C" fn start(_: *mut Instance, _: *mut ErrorBuffer) -> Status {
        Status::ERROR
    }
    unsafe extern "C" fn shutdown(_: *mut Instance) {}
    unsafe extern "C" fn poll(_: *mut Instance, _: *mut Slice<Series>, _: *mut ErrorBuffer) -> Status {
        Status::ERROR
    }
    unsafe extern "C" fn touch(_: *mut Instance, _: TouchEvent, _: *mut ErrorBuffer) -> Status {
        Status::ERROR
    }
    unsafe extern "C" fn render(
        _: *mut Instance,
        _: *const RenderInput,
        _: *mut RenderOutput,
        _: *mut ErrorBuffer,
    ) -> Status {
        Status::ERROR
    }

    /// Has every function, so it suits any kind.
    static FULL: PluginVTable = PluginVTable {
        get_config: Some(get_config),
        init: Some(init),
        set_config: Some(set_config),
        get_series: Some(get_series),
        start: Some(start),
        shutdown: Some(shutdown),
        poll: Some(poll),
        touch: Some(touch),
        render: Some(render),
    };

    fn str_of(s: &'static str) -> Str {
        Str { ptr: s.as_ptr(), len: s.len() }
    }

    fn descriptor(name: &'static str, kind: PluginKind, table: &PluginVTable) -> PluginDescriptor {
        PluginDescriptor { name: str_of(name), kind, vtable: table }
    }

    fn add(r: &mut Registry, library: &str, d: PluginDescriptor) {
        // SAFETY: the descriptor points to live data.
        unsafe { r.add(library, [0, 1, 2, 3], &d) };
    }

    fn names(r: &Registry) -> Vec<&str> {
        r.plugins().iter().map(|p| p.name.as_str()).collect()
    }

    #[test]
    fn the_first_plugin_of_a_name_wins() {
        let mut r = Registry::default();
        add(&mut r, "a.so", descriptor("x", PluginKind::BUTTON, &FULL));
        add(&mut r, "b.so", descriptor("x", PluginKind::VISUAL, &FULL));
        add(&mut r, "b.so", descriptor("y", PluginKind::VISUAL, &FULL));
        assert_eq!(names(&r), ["x", "y"], "the rest of the second library still loads");
        assert_eq!(r.get("x").unwrap().library, "a.so");
        assert_eq!(r.get("x").unwrap().kind, PluginKind::BUTTON);
        assert_eq!(r.problems(), ["b.so: plugin 'x' rejected: already provided by a.so"]);
    }

    #[test]
    fn unusable_plugins_are_rejected_and_do_not_claim_the_name() {
        let mut r = Registry::default();
        let none = PluginVTable { render: None, touch: None, ..FULL };
        add(&mut r, "a.so", descriptor("x", PluginKind::BUTTON, &none));
        add(&mut r, "a.so", descriptor("k", PluginKind(99), &FULL));
        add(&mut r, "a.so", descriptor("", PluginKind::BUTTON, &FULL));
        add(&mut r, "a.so", PluginDescriptor { name: str_of("n"), kind: PluginKind::VISUAL, vtable: std::ptr::null() });
        static BAD: [u8; 2] = [0xff, 0xfe];
        let not_utf8 = Str { ptr: BAD.as_ptr(), len: 2 };
        add(&mut r, "a.so", PluginDescriptor { name: not_utf8, kind: PluginKind::VISUAL, vtable: &FULL });
        assert!(r.plugins().is_empty());
        assert_eq!(r.problems().len(), 5, "{:?}", r.problems());
        assert!(r.problems()[0].ends_with("plugin 'x' rejected: a button needs touch, render"), "{:?}", r.problems());
        assert!(r.problems()[1].contains("unknown kind 99"));
        add(&mut r, "b.so", descriptor("x", PluginKind::BUTTON, &FULL));
        assert_eq!(names(&r), ["x"]);
    }

    #[test]
    fn each_kind_needs_its_own_functions() {
        let empty = PluginVTable {
            get_config: None,
            init: None,
            set_config: None,
            get_series: None,
            start: None,
            shutdown: None,
            poll: None,
            touch: None,
            render: None,
        };
        let common = ["get_config", "init", "set_config", "start", "shutdown"];
        let extra = |kind| {
            let mut m = missing_functions(kind, &empty);
            m.retain(|f| !common.contains(f));
            m
        };
        assert_eq!(missing_functions(PluginKind::VISUAL, &empty).len(), common.len() + 1);
        assert_eq!(extra(PluginKind::DATA_SOURCE), ["get_series", "poll"]);
        assert_eq!(extra(PluginKind::BUTTON), ["touch", "render"]);
        assert_eq!(extra(PluginKind::SCROLL_BAR), ["touch", "render"]);
        assert_eq!(extra(PluginKind::VISUAL), ["render"]);
    }

    static CAPABILITIES_ASKED: AtomicBool = AtomicBool::new(false);

    unsafe extern "C" fn newer_version() -> Versions {
        Versions { plugin: [0, 9, 9, 9], interface: [0, 0, 2, 0] }
    }
    unsafe extern "C" fn newer_patch() -> Versions {
        Versions { plugin: [0, 9, 9, 9], interface: [0, INTERFACE_VERSION[1], INTERFACE_VERSION[2], 200] }
    }
    unsafe extern "C" fn asked_capabilities() -> Slice<PluginDescriptor> {
        CAPABILITIES_ASKED.store(true, Ordering::SeqCst);
        Slice { ptr: std::ptr::null(), len: 0 }
    }
    unsafe extern "C" fn one_capability() -> Slice<PluginDescriptor> {
        static LIST: [PluginDescriptor; 1] = [PluginDescriptor {
            name: Str { ptr: b"one".as_ptr(), len: 3 },
            kind: PluginKind::VISUAL,
            vtable: &FULL,
        }];
        Slice { ptr: LIST.as_ptr(), len: LIST.len() }
    }

    #[test]
    fn version_is_checked_before_anything_else() {
        let mut r = Registry::default();
        // SAFETY: the stand-ins follow the interface.
        unsafe { r.register("new.so", newer_version, asked_capabilities) };
        assert!(!CAPABILITIES_ASKED.load(Ordering::SeqCst));
        assert_eq!(r.problems(), ["new.so: incompatible: built for plugin interface 0.2.0, this application uses 0.1.0"]);
        // SAFETY: as above.
        unsafe { r.register("empty.so", newer_patch, asked_capabilities) };
        assert!(CAPABILITIES_ASKED.load(Ordering::SeqCst));
        assert_eq!(r.problems()[1], "empty.so: offers no plugins");
        // SAFETY: as above.
        unsafe { r.register("ok.so", newer_patch, one_capability) };
        assert_eq!(names(&r), ["one"], "a different C is compatible");
        assert_eq!(r.get("one").unwrap().version, [0, 9, 9, 9]);
    }

    /// A fresh, empty folder.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nexus-plugins-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_missing_folder_is_not_a_problem() {
        let dir = scratch("missing");
        let r = Registry::load(&dir.join("nope"));
        assert!(r.plugins().is_empty() && r.problems().is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn broken_libraries_are_flagged_in_file_name_order_and_other_files_ignored() {
        let dir = scratch("broken");
        let ext = std::env::consts::DLL_EXTENSION;
        for name in ["b", "a"] {
            std::fs::write(dir.join(format!("{name}.{ext}")), b"not a library").unwrap();
        }
        std::fs::write(dir.join("readme.txt"), b"hello").unwrap();
        std::fs::create_dir(dir.join(format!("folder.{ext}"))).unwrap();
        let r = Registry::load(&dir);
        assert!(r.plugins().is_empty());
        assert_eq!(r.problems().len(), 2, "{:?}", r.problems());
        assert!(r.problems()[0].starts_with(&format!("a.{ext}: cannot load")), "{:?}", r.problems());
        assert!(r.problems()[1].starts_with(&format!("b.{ext}: cannot load")), "{:?}", r.problems());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn flags_sections_and_sources_that_cannot_work() {
        let mut r = Registry::default();
        add(&mut r, "a.so", descriptor("btn", PluginKind::BUTTON, &FULL));
        add(&mut r, "a.so", descriptor("vis", PluginKind::VISUAL, &FULL));
        add(&mut r, "a.so", descriptor("src", PluginKind::DATA_SOURCE, &FULL));
        let cfg = Config::parse(
            "sources:\n\
             \x20 good: {plugin: src}\n\
             \x20 gone: {plugin: nope}\n\
             \x20 wrong: {plugin: btn}\n\
             screens:\n  a:\n    sections:\n\
             \x20     - {name: ok-button, width: 10, plugin: btn}\n\
             \x20     - {name: ok-visual, width: 10, plugin: vis, source: good.total}\n\
             \x20     - {name: missing, width: 10, plugin: nope}\n\
             \x20     - {name: shown-source, width: 10, plugin: src}\n\
             \x20     - {name: fed-button, width: 10, plugin: btn, source: good}\n\
             \x20     - {name: starved, width: 10, plugin: vis, source: [good, gone.x]}\n\
             \x20     - {name: text, width: 10, type: textlabel, text: t}\n\
             \x20     - {name: pile, width: 10, stack: [{plugin: vis, height: 10}, {plugin: btn, height: 10}]}\n",
            Path::new("."),
        )
        .unwrap();
        let flags: Vec<String> = r.check(&cfg).iter().map(Flag::to_string).collect();
        let want = [
            "source 'gone': plugin 'nope': not loaded",
            "source 'wrong': plugin 'btn': is a button, not a data source",
            "screen 'a', section 'missing': plugin 'nope': not loaded",
            "screen 'a', section 'shown-source': plugin 'src': is a data source",
            "screen 'a', section 'fed-button': plugin 'btn': is a button, which takes no 'source'",
            "screen 'a', section 'starved': plugin 'vis': its data source 'gone' is unavailable",
            "screen 'a', section 'pile', item 2: plugin 'btn': is a button, which cannot be stacked",
        ];
        assert_eq!(flags.len(), want.len(), "{flags:#?}");
        for (got, want) in flags.iter().zip(want) {
            assert!(got.starts_with(want), "{got:?} does not start with {want:?}");
        }
    }
}
