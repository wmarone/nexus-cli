//! Data sources: one thread each, which polls its instance on schedule and
//! publishes the series for the visuals that draw from it.
//!
//! The application does the routing: a source and its visuals share only a
//! [`Feed`]. Each poll's values are copied on the source's thread, and a visual
//! holds on to the copy it is drawing for as long as it needs it.

use std::ffi::c_void;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nexus_plugin_api as api;
use nexus_plugin_api::{ElementType, InstanceConfig, PluginVTable, Series, SeriesInfo, Slice, Str, Value};

use super::{Failure, Mailbox, call, create, lock, required, str_of};
use crate::host::TextService;

/// This many failed polls in a row and the source is discarded.
pub const MAX_POLL_FAILURES: u32 = 3;
/// Most series names to list when `source` asks for one that does not exist.
const NAMES_SHOWN: usize = 6;

// ------------------------------------------------------------------------ data

/// The application's copy of a series description.
pub struct SeriesMeta {
    name: String,
    label: String,
    unit: String,
    element_type: ElementType,
    min: Option<Value>,
    max: Option<Value>,
}

impl SeriesMeta {
    /// The description as a plugin sees it, borrowing from `self`.
    fn info(&self) -> SeriesInfo {
        let none = Value { u64: 0 };
        SeriesInfo {
            name: str_of(&self.name),
            label: str_of(&self.label),
            unit: str_of(&self.unit),
            element_type: self.element_type,
            has_min: self.min.is_some().into(),
            has_max: self.max.is_some().into(),
            min: self.min.unwrap_or(none),
            max: self.max.unwrap_or(none),
        }
    }
}

/// The application's copy of a series' values, oldest first.
pub enum Samples {
    U32(Vec<u32>),
    U64(Vec<u64>),
    I32(Vec<i32>),
    I64(Vec<i64>),
    F32(Vec<f32>),
    F64(Vec<f64>),
}

impl Samples {
    /// Where the values are, and how many there are.
    fn raw(&self) -> (*const c_void, usize) {
        fn of<T>(v: &[T]) -> (*const c_void, usize) {
            (v.as_ptr().cast(), v.len())
        }
        match self {
            Samples::U32(v) => of(v),
            Samples::U64(v) => of(v),
            Samples::I32(v) => of(v),
            Samples::I64(v) => of(v),
            Samples::F32(v) => of(v),
            Samples::F64(v) => of(v),
        }
    }
}

// ------------------------------------------------------------------------ feed

#[derive(Default)]
struct Published {
    /// Set once, when the source has started.
    series: Option<Arc<[SeriesMeta]>>,
    /// The newest poll: one entry for each series.
    data: Option<Arc<Vec<Samples>>>,
    /// Counts failed polls, and holds the latest message.
    errors: u64,
    error: String,
    /// The source has been discarded, and why.
    gone: Option<String>,
}

/// What a source publishes, and who to tell.
pub struct Feed {
    pub name: String,
    published: Mutex<Published>,
    subscribers: Mutex<Vec<Arc<Mailbox>>>,
}

impl Feed {
    pub fn new(name: &str) -> Arc<Feed> {
        Arc::new(Feed { name: name.to_string(), published: Mutex::default(), subscribers: Mutex::default() })
    }

    /// Have `mailbox` asked to render whenever something is published.
    pub fn subscribe(&self, mailbox: Arc<Mailbox>) {
        lock(&self.subscribers).push(mailbox);
    }

    fn publish(&self, change: impl FnOnce(&mut Published)) {
        change(&mut lock(&self.published));
        for subscriber in lock(&self.subscribers).iter() {
            subscriber.request_render();
        }
    }

    /// The source will publish nothing more.
    pub fn fail(&self, why: &str) {
        self.publish(|p| p.gone = Some(why.to_string()));
    }
}

// --------------------------------------------------------------------- reading

/// One entry of a visual's `source`: a whole source, or one of its series.
pub struct Selection {
    pub feed: Arc<Feed>,
    pub series: Option<String>,
}

/// What one visual draws from, once every source has described its series.
#[derive(Default)]
pub struct Inputs {
    /// The sources used, each with the count of its errors already shown.
    feeds: Vec<(Arc<Feed>, u64)>,
    /// In the order `source` names them: which feed, and which of its series.
    picks: Vec<(usize, usize)>,
}

/// One selected series: its source's descriptions and newest values, and which
/// of them it is.
type Pick = (Arc<[SeriesMeta]>, Option<Arc<Vec<Samples>>>, usize);

/// The selected series as they stood at one moment.
pub struct Held(Vec<Pick>);

impl Held {
    /// The descriptions, borrowing from `self`.
    pub fn infos(&self) -> Vec<SeriesInfo> {
        self.0.iter().map(|(metas, _, i)| metas[*i].info()).collect()
    }

    /// The descriptions and values, borrowing from `self`. A source that has
    /// not been polled yet has no values.
    pub fn series(&self) -> Vec<Series> {
        self.0
            .iter()
            .map(|(metas, data, i)| {
                let (values, len) = data.as_ref().map_or((std::ptr::null(), 0), |d| d[*i].raw());
                Series { info: metas[*i].info(), values, len }
            })
            .collect()
    }
}

fn unavailable(source: &str, why: &str) -> String {
    format!("data source '{source}' is unavailable: {why}")
}

impl Inputs {
    /// Find the series `wanted` names. `None` while a source has yet to start;
    /// an error if one never will, or lacks a series.
    pub fn resolve(wanted: &[Selection]) -> Result<Option<Inputs>, String> {
        let mut inputs = Inputs::default();
        let mut waiting = false;
        for selection in wanted {
            let feed = &selection.feed;
            let published = lock(&feed.published);
            if let Some(why) = &published.gone {
                return Err(unavailable(&feed.name, why));
            }
            let Some(metas) = &published.series else {
                waiting = true;
                continue;
            };
            let at = match inputs.feeds.iter().position(|(f, _)| Arc::ptr_eq(f, feed)) {
                Some(at) => at,
                None => {
                    inputs.feeds.push((feed.clone(), 0));
                    inputs.feeds.len() - 1
                }
            };
            match &selection.series {
                None => inputs.picks.extend((0..metas.len()).map(|i| (at, i))),
                Some(name) => match metas.iter().position(|m| m.name == *name) {
                    Some(i) => inputs.picks.push((at, i)),
                    None => return Err(no_such_series(&feed.name, name, metas)),
                },
            }
        }
        Ok((!waiting).then_some(inputs))
    }

    /// An error if a source has been discarded; otherwise any poll failure not
    /// reported before.
    pub fn check(&mut self) -> Result<Option<String>, String> {
        let mut news = None;
        for (feed, seen) in &mut self.feeds {
            let published = lock(&feed.published);
            if let Some(why) = &published.gone {
                return Err(unavailable(&feed.name, why));
            }
            if published.errors != *seen {
                *seen = published.errors;
                news = Some(format!("data source '{}': {}", feed.name, published.error));
            }
        }
        Ok(news)
    }

    /// The selected series with their newest values.
    pub fn latest(&self) -> Held {
        // One look at each source, so that its series agree with each other.
        let looks: Vec<_> = self
            .feeds
            .iter()
            .map(|(feed, _)| {
                let published = lock(&feed.published);
                (published.series.clone(), published.data.clone())
            })
            .collect();
        let held = self.picks.iter().filter_map(|&(at, i)| {
            let (metas, data) = &looks[at];
            Some((metas.clone()?, data.clone(), i))
        });
        Held(held.collect())
    }
}

fn no_such_series(source: &str, wanted: &str, metas: &[SeriesMeta]) -> String {
    let mut names: Vec<&str> = metas.iter().take(NAMES_SHOWN).map(|m| m.name.as_str()).collect();
    if metas.len() > names.len() {
        names.push("...");
    }
    format!("source '{source}' has no series '{wanted}'; it has {}", names.join(", "))
}

// --------------------------------------------------------------------- copying

/// # Safety
/// A non-empty array must be valid for reads for `'a`.
unsafe fn array<'a, T>(ptr: *const T, len: usize) -> Result<&'a [T], Failure> {
    match len {
        0 => Ok(&[]),
        _ if ptr.is_null() || !ptr.is_aligned() => Err(Failure::Fatal("returned an unusable array".into())),
        // SAFETY: guaranteed by the caller.
        _ => Ok(unsafe { std::slice::from_raw_parts(ptr, len) }),
    }
}

/// # Safety
/// A non-empty `s` must be valid for reads.
unsafe fn owned(s: Str) -> Result<String, Failure> {
    // SAFETY: guaranteed by the caller.
    let bytes = unsafe { array(s.ptr, s.len) }?;
    String::from_utf8(bytes.to_vec()).map_err(|_| Failure::Fatal("returned text that is not UTF-8".into()))
}

/// # Safety
/// `list` must be as `get_series` returned it.
unsafe fn copy_metas(list: Slice<SeriesInfo>) -> Result<Vec<SeriesMeta>, Failure> {
    let known = [
        ElementType::U32,
        ElementType::U64,
        ElementType::I32,
        ElementType::I64,
        ElementType::F32,
        ElementType::F64,
    ];
    let mut metas: Vec<SeriesMeta> = Vec::new();
    // SAFETY: guaranteed by the caller.
    for info in unsafe { array(list.ptr, list.len) }? {
        // SAFETY: as above.
        let (name, label, unit) = unsafe { (owned(info.name)?, owned(info.label)?, owned(info.unit)?) };
        if name.is_empty() || metas.iter().any(|m| m.name == name) {
            return Err(Failure::Fatal(format!("series names must be unique and not empty, not '{name}'")));
        }
        if !known.contains(&info.element_type) {
            let message = format!("series '{name}' has unknown element type {}", info.element_type.0);
            return Err(Failure::Fatal(message));
        }
        metas.push(SeriesMeta {
            name,
            label,
            unit,
            element_type: info.element_type,
            min: (info.has_min != 0).then_some(info.min),
            max: (info.has_max != 0).then_some(info.max),
        });
    }
    Ok(metas)
}

/// # Safety
/// `list` must be as `poll` returned it.
unsafe fn copy_samples(list: Slice<Series>, metas: &[SeriesMeta]) -> Result<Vec<Samples>, Failure> {
    // SAFETY: guaranteed by the caller.
    let list = unsafe { array(list.ptr, list.len) }?;
    if list.len() != metas.len() {
        let message = format!("poll returned {} series, expected {}", list.len(), metas.len());
        return Err(Failure::Fatal(message));
    }
    let copy = |(series, meta): (&Series, &SeriesMeta)| {
        // SAFETY: guaranteed by the caller.
        let name = unsafe { owned(series.info.name) }?;
        if name != meta.name || series.info.element_type != meta.element_type {
            return Err(Failure::Fatal(format!("poll changed series '{}'", meta.name)));
        }
        let (p, n) = (series.values, series.len);
        // SAFETY: `values` holds `len` values of the series' element type.
        unsafe {
            Ok(match meta.element_type {
                ElementType::U32 => Samples::U32(array(p.cast(), n)?.to_vec()),
                ElementType::U64 => Samples::U64(array(p.cast(), n)?.to_vec()),
                ElementType::I32 => Samples::I32(array(p.cast(), n)?.to_vec()),
                ElementType::I64 => Samples::I64(array(p.cast(), n)?.to_vec()),
                ElementType::F32 => Samples::F32(array(p.cast(), n)?.to_vec()),
                ElementType::F64 => Samples::F64(array(p.cast(), n)?.to_vec()),
                // `copy_metas` lets no other through.
                _ => return Err(Failure::Fatal("unknown element type".into())),
            })
        }
    };
    list.iter().zip(metas).map(copy).collect()
}

// ---------------------------------------------------------------------- worker

/// Everything needed to create one source.
pub struct SourceSetup {
    pub plugin: String,
    pub vtable: PluginVTable,
    pub yaml: String,
    pub base_dir: String,
    pub interval: Duration,
}

pub struct SourceWorker {
    pub setup: SourceSetup,
    pub mailbox: Arc<Mailbox>,
    pub feed: Arc<Feed>,
    pub text: TextService,
}

impl SourceWorker {
    /// The instance's whole life.
    pub fn run(self) {
        let created = create(&self.setup.vtable, &self.setup.plugin, self.text.clone(), self.mailbox.clone());
        let instance = match created {
            Ok(instance) => instance,
            // Nothing was created, so there is nothing to shut down.
            Err(e) => return self.discard(&format!("cannot start: {}", e.message())),
        };
        let ended = self.start(instance).map_err(|e| format!("cannot start: {}", e.message()));
        let ended = ended.and_then(|series| self.serve(instance, series));
        // Tell the visuals first: `shutdown` may take a while.
        if let Err(message) = ended {
            self.discard(&message);
        }
        if let Some(shutdown) = self.setup.vtable.shutdown {
            // SAFETY: `instance` came from `init`, and this is its last call.
            unsafe { shutdown(instance) };
        }
    }

    /// Configure and start the instance, and return its series.
    fn start(&self, instance: *mut api::Instance) -> Result<Arc<[SeriesMeta]>, Failure> {
        let set_config = required(self.setup.vtable.set_config, "set_config")?;
        let get_series = required(self.setup.vtable.get_series, "get_series")?;
        let start = required(self.setup.vtable.start, "start")?;
        let config = InstanceConfig {
            yaml: str_of(&self.setup.yaml),
            base_dir: str_of(&self.setup.base_dir),
            width: 0,
            height: 0,
            update_interval_ms: u32::try_from(self.setup.interval.as_millis()).unwrap_or(u32::MAX),
            series: Slice { ptr: std::ptr::null(), len: 0 },
        };
        // SAFETY: `instance` is live, and `config` outlives the call.
        call(|e| unsafe { set_config(instance, &config, e) })?;
        let mut list = Slice { ptr: std::ptr::null(), len: 0 };
        // SAFETY: `instance` is live.
        call(|e| unsafe { get_series(instance, &mut list, e) })?;
        // SAFETY: the list is valid until the next call to the instance.
        let series: Arc<[SeriesMeta]> = unsafe { copy_metas(list) }?.into();
        // SAFETY: `instance` is live.
        call(|e| unsafe { start(instance, e) })?;
        Ok(series)
    }

    /// Poll at once and then every interval, until told to stop. An error means
    /// the instance is to be discarded.
    fn serve(&self, instance: *mut api::Instance, series: Arc<[SeriesMeta]>) -> Result<(), String> {
        self.feed.publish(|p| p.series = Some(series.clone()));
        let mut next = Instant::now();
        let mut failures = 0;
        while self.mailbox.sleep_until(next) {
            match self.poll(instance, &series) {
                Ok(samples) => {
                    failures = 0;
                    self.feed.publish(|p| p.data = Some(Arc::new(samples)));
                }
                Err(Failure::Error(m)) => {
                    failures += 1;
                    if failures >= MAX_POLL_FAILURES {
                        return Err(format!("poll failed {failures} times in a row: {m}"));
                    }
                    let message = format!("poll failed: {m}");
                    self.log(&message);
                    self.feed.publish(|p| {
                        p.errors += 1;
                        p.error = message;
                    });
                }
                Err(Failure::Fatal(m)) => return Err(format!("poll failed: {m}")),
            }
            // Keep to the schedule, but do not hurry to catch up with it.
            next += self.setup.interval;
            let now = Instant::now();
            if next <= now {
                next = now + self.setup.interval;
            }
        }
        Ok(())
    }

    fn poll(&self, instance: *mut api::Instance, series: &[SeriesMeta]) -> Result<Vec<Samples>, Failure> {
        let poll = required(self.setup.vtable.poll, "poll")?;
        let mut list = Slice { ptr: std::ptr::null(), len: 0 };
        // SAFETY: `instance` is live.
        call(|e| unsafe { poll(instance, &mut list, e) })?;
        // SAFETY: the data is valid until the next call to the instance.
        unsafe { copy_samples(list, series) }
    }

    fn log(&self, message: &str) {
        eprintln!("nexus-cli: warning: source '{}': plugin '{}': {message}", self.feed.name, self.setup.plugin);
    }

    fn discard(&self, message: &str) {
        self.log(&format!("{message} (discarded)"));
        self.feed.fail(message);
    }
}
