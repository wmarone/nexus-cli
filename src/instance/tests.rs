//! Instances driven by a stand-in plugin, through the same C ABI as real ones.

use std::sync::{Arc, Condvar, Mutex};

use nexus_plugin_api::{ElementType, Host, Instance, PluginDescriptor, SeriesInfo, Value};

use super::*;
use crate::instance::source::MAX_POLL_FAILURES;
use crate::error::PlatformError;
use crate::plugins::Registry;
use crate::runner::Outside;
use crate::text::{TextLayer, TextRasterizer, TextStyle};

struct NoText;
impl TextRasterizer for NoText {
    fn draw(&mut self, _: &str, _: &TextStyle) -> Result<TextLayer, PlatformError> {
        Ok(TextLayer::transparent())
    }
}

/// How one stand-in plugin behaves.
#[derive(Clone, Copy)]
struct Script {
    /// The call that returns `status`: `init`, `set_config`, `get_series`,
    /// `start`, `poll`, `touch` or `render`.
    fail: &'static str,
    /// How many of those calls fail before they start to succeed.
    times: u32,
    status: Status,
    next_render_ms: u32,
    /// Return one byte too few from `render`, or one series too few from
    /// `poll`.
    short: bool,
}

const GOOD: Script = Script { fail: "", times: u32::MAX, status: Status::ERROR, next_render_ms: 0, short: false };

/// The series one `render` was given: names and values.
type Frame = Vec<(String, Vec<f64>)>;

/// What a test sees of its plugin, found by the plugin's name.
struct Probe {
    name: &'static str,
    script: Script,
    calls: Mutex<Vec<String>>,
    /// While true, `touch` and `set_config` do not return.
    stuck: Mutex<bool>,
    released: Condvar,
    host: Mutex<Option<usize>>,
    failed: Mutex<u32>,
    /// What each `render` was given.
    seen: Mutex<Vec<Frame>>,
    interval_ms: Mutex<u32>,
}

static PROBES: Mutex<Vec<Arc<Probe>>> = Mutex::new(Vec::new());

fn probe(name: &'static str, script: Script) -> Arc<Probe> {
    let p = Arc::new(Probe {
        name,
        script,
        calls: Mutex::new(Vec::new()),
        stuck: Mutex::new(false),
        released: Condvar::new(),
        host: Mutex::new(None),
        failed: Mutex::new(0),
        seen: Mutex::new(Vec::new()),
        interval_ms: Mutex::new(0),
    });
    let mut all = lock(&PROBES);
    assert!(all.iter().all(|p| p.name != name), "probe names must be unique");
    all.push(p.clone());
    p
}

impl Probe {
    fn calls(&self) -> Vec<String> {
        lock(&self.calls).clone()
    }

    fn count(&self, prefix: &str) -> usize {
        self.calls().iter().filter(|c| c.starts_with(prefix)).count()
    }

    fn stick(&self, stuck: bool) {
        *lock(&self.stuck) = stuck;
        self.released.notify_all();
    }

    fn wait_while_stuck(&self) {
        let mut stuck = lock(&self.stuck);
        while *stuck {
            stuck = self.released.wait(stuck).unwrap();
        }
    }

    /// Ask for a render from this (foreign) thread.
    fn request_render(&self) {
        let host = lock(&self.host).expect("init ran") as *const Host;
        // SAFETY: a `Host` is never freed.
        unsafe { ((*host).request_render)((*host).context) };
    }

    /// Record `call`, and fail it if the script says to.
    fn answer(&self, call: &str, record: String, error: *mut ErrorBuffer) -> Status {
        lock(&self.calls).push(record);
        if self.script.fail != call || *lock(&self.failed) >= self.script.times {
            return Status::OK;
        }
        *lock(&self.failed) += 1;
        let message = format!("{call} said no");
        // SAFETY: the host's buffer has room for the message.
        unsafe {
            std::ptr::copy_nonoverlapping(message.as_ptr(), (*error).data, message.len());
            (*error).len = message.len();
        }
        self.script.status
    }
}

struct Fake {
    probe: Arc<Probe>,
    width: u32,
    pixels: Vec<u8>,
    renders: u8,
    /// A source's data, and the views of it that were last handed out.
    totals: Vec<f32>,
    counts: Vec<u32>,
    infos: Vec<SeriesInfo>,
    list: Vec<Series>,
}

/// # Safety
/// `i` came from `init` below.
unsafe fn state<'a>(i: *mut Instance) -> &'a mut Fake {
    unsafe { &mut *i.cast::<Fake>() }
}

unsafe fn string(s: Str) -> String {
    match s.len {
        0 => String::new(),
        n => String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(s.ptr, n) }).into_owned(),
    }
}

unsafe extern "C" fn get_config(_: Str) -> Str {
    Str { ptr: std::ptr::null(), len: 0 }
}

unsafe extern "C" fn init(name: Str, host: *const Host, out: *mut *mut Instance, error: *mut ErrorBuffer) -> Status {
    let name = unsafe { string(name) };
    let probe = lock(&PROBES).iter().find(|p| p.name == name).expect("probe").clone();
    *lock(&probe.host) = Some(host as usize);
    let status = probe.answer("init", "init".into(), error);
    if status == Status::OK {
        let state = Box::new(Fake {
            probe,
            width: 0,
            pixels: Vec::new(),
            renders: 0,
            totals: Vec::new(),
            counts: Vec::new(),
            infos: Vec::new(),
            list: Vec::new(),
        });
        unsafe { *out = Box::into_raw(state).cast() };
    }
    status
}

unsafe extern "C" fn set_config(i: *mut Instance, c: *const InstanceConfig, error: *mut ErrorBuffer) -> Status {
    let (s, c) = unsafe { (state(i), &*c) };
    s.width = c.width;
    s.pixels = vec![0; (c.width * c.height * 4) as usize];
    let (yaml, base) = unsafe { (string(c.yaml), string(c.base_dir)) };
    let record = format!("set_config {}x{} {} {base} {yaml}", c.width, c.height, c.series.len);
    *lock(&s.probe.interval_ms) = c.update_interval_ms;
    s.probe.wait_while_stuck();
    s.probe.answer("set_config", record.trim_end().to_string(), error)
}

fn str_in(s: &'static str) -> Str {
    Str { ptr: s.as_ptr(), len: s.len() }
}

/// A source's two series: `total`, from 0 to 100, and `count`.
fn series_info(name: &'static str, element_type: ElementType) -> SeriesInfo {
    let limited = name == "total";
    SeriesInfo {
        name: str_in(name),
        label: str_in(name),
        unit: str_in(""),
        element_type,
        has_min: limited.into(),
        has_max: limited.into(),
        min: Value { f32: 0.0 },
        max: Value { f32: 100.0 },
    }
}

unsafe extern "C" fn get_series(i: *mut Instance, out: *mut Slice<SeriesInfo>, error: *mut ErrorBuffer) -> Status {
    let s = unsafe { state(i) };
    s.infos = vec![series_info("total", ElementType::F32), series_info("count", ElementType::U32)];
    unsafe { *out = Slice { ptr: s.infos.as_ptr(), len: s.infos.len() } };
    s.probe.answer("get_series", "get_series".into(), error)
}

/// Poll `n` adds `n * 10` to `total` and `n` to `count`.
unsafe extern "C" fn poll(i: *mut Instance, out: *mut Slice<Series>, error: *mut ErrorBuffer) -> Status {
    let s = unsafe { state(i) };
    let n = s.counts.len() as u32 + 1;
    s.totals.push(n as f32 * 10.0);
    s.counts.push(n);
    s.list = vec![
        Series { info: s.infos[0], values: s.totals.as_ptr().cast(), len: s.totals.len() },
        Series { info: s.infos[1], values: s.counts.as_ptr().cast(), len: s.counts.len() },
    ];
    let len = s.list.len() - usize::from(s.probe.script.short);
    unsafe { *out = Slice { ptr: s.list.as_ptr(), len } };
    s.probe.answer("poll", "poll".into(), error)
}

/// What a plugin makes of the series it is given.
unsafe fn read(input: &RenderInput) -> Frame {
    if input.series.len == 0 {
        return Vec::new();
    }
    let list = unsafe { std::slice::from_raw_parts(input.series.ptr, input.series.len) };
    list.iter()
        .map(|s| {
            let values = match s.len {
                0 => Vec::new(),
                n if s.info.element_type == ElementType::F32 => {
                    unsafe { std::slice::from_raw_parts(s.values.cast::<f32>(), n) }.iter().map(|&v| v.into()).collect()
                }
                n => unsafe { std::slice::from_raw_parts(s.values.cast::<u32>(), n) }.iter().map(|&v| v.into()).collect(),
            };
            (unsafe { string(s.info.name) }, values)
        })
        .collect()
}

unsafe extern "C" fn start(i: *mut Instance, error: *mut ErrorBuffer) -> Status {
    unsafe { state(i) }.probe.answer("start", "start".into(), error)
}

unsafe extern "C" fn shutdown(i: *mut Instance) {
    let s = unsafe { Box::from_raw(i.cast::<Fake>()) };
    lock(&s.probe.calls).push("shutdown".into());
}

unsafe extern "C" fn touch(i: *mut Instance, e: TouchEvent, error: *mut ErrorBuffer) -> Status {
    let probe = unsafe { state(i) }.probe.clone();
    let phase = ["?", "down", "move", "up", "lost"][e.phase.0 as usize];
    let status = probe.answer("touch", format!("touch {phase} {}", e.x), error);
    probe.wait_while_stuck();
    status
}

unsafe extern "C" fn render(
    i: *mut Instance,
    input: *const RenderInput,
    out: *mut RenderOutput,
    error: *mut ErrorBuffer,
) -> Status {
    let s = unsafe { state(i) };
    s.renders = s.renders.wrapping_add(1);
    lock(&s.probe.seen).push(unsafe { read(&*input) });
    // Opaque, with the render count as its shade.
    for p in s.pixels.chunks_mut(4) {
        p.copy_from_slice(&[s.renders, s.renders, s.renders, 255]);
    }
    let script = s.probe.script;
    unsafe {
        *out = RenderOutput {
            pixels: s.pixels.as_ptr(),
            len: s.pixels.len() - usize::from(script.short),
            next_render_ms: script.next_render_ms,
        };
    }
    s.probe.answer("render", "render".into(), error)
}

static SOURCE_TABLE: PluginVTable = PluginVTable {
    get_config: Some(get_config),
    init: Some(init),
    set_config: Some(set_config),
    get_series: Some(get_series),
    start: Some(start),
    shutdown: Some(shutdown),
    poll: Some(poll),
    touch: None,
    render: None,
};

static TABLE: PluginVTable = PluginVTable {
    get_config: Some(get_config),
    init: Some(init),
    set_config: Some(set_config),
    get_series: Some(get_series),
    start: Some(start),
    shutdown: Some(shutdown),
    poll: None,
    touch: Some(touch),
    render: Some(render),
};

const WIDTH: u32 = 20;
const AT: ItemId = ItemId { screen: 0, section: 0, item: 0 };
const NOTICE_IN_TESTS: Duration = Duration::from_millis(500);
/// Far longer than anything takes, so that a busy machine cannot fail a test.
const PATIENCE: Duration = Duration::from_secs(20);

fn spawn(name: &'static str) -> Instances {
    let setup = Setup {
        at: format!("test '{name}'"),
        plugin: name.into(),
        vtable: TABLE,
        width: WIDTH,
        height: 48,
        sources: Vec::new(),
        yaml: "a: 1".into(),
        base_dir: "/cfg".into(),
        notice: NOTICE_IN_TESTS,
    };
    let text = TextService::start(|| Ok(NoText)).unwrap();
    Instances(vec![Running::item(AT, true, setup, text).unwrap()])
}

/// Wait for `done`, failing the test if it never comes.
fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Wait for the first picture.
fn drawn(i: &Instances) {
    i.wait_until_drawn(PATIENCE);
    assert!(i.0[0].mailbox.published(), "never drawn");
}

/// A pixel of the published picture, and the state.
fn shown(i: &Instances) -> (Vec<u8>, State) {
    let out = lock(&i.0[0].mailbox.outbox);
    assert_eq!(out.picture.len(), (WIDTH * 48 * 4) as usize);
    // Inside the outline of an error box.
    let at = (2 * WIDTH as usize + 2) * 4;
    (out.picture[at..at + 4].to_vec(), out.state)
}

const ERROR_RED: [u8; 4] = [0, 0, 64, 255];

fn at(phase: Phase, x: i32) -> PluginTouch {
    PluginTouch { phase, x }
}

#[test]
fn an_instance_is_configured_started_drawn_and_shut_down() {
    let p = probe("life", GOOD);
    let i = spawn("life");
    drawn(&i);
    assert_eq!(shown(&i), (vec![1, 1, 1, 255], State::Running));
    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(p.count("render"), 1, "nothing asked for another");
    i.shutdown();
    assert_eq!(p.calls(), ["init", "set_config 20x48 0 /cfg a: 1", "start", "render", "shutdown"]);
}

#[test]
fn startup_failures_discard_the_instance() {
    for (name, fail, calls) in [
        ("bad-init", "init", &["init"][..]),
        ("bad-config", "set_config", &["init", "set_config", "shutdown"][..]),
        ("bad-start", "start", &["init", "set_config", "start", "shutdown"][..]),
    ] {
        let p = probe(name, Script { fail, ..GOOD });
        let i = spawn(name);
        wait(name, || i.0[0].thread.is_finished());
        assert_eq!(shown(&i), (ERROR_RED.to_vec(), State::Discarded), "{name}");
        let got: Vec<String> = p.calls().iter().map(|c| c.split(' ').next().unwrap().to_string()).collect();
        assert_eq!(got, calls, "{name}");
        i.shutdown();
        assert_eq!(p.count("shutdown"), calls.iter().filter(|c| **c == "shutdown").count(), "only once");
    }
}

#[test]
fn a_touch_error_is_shown_for_a_while_and_the_instance_carries_on() {
    let p = probe("touchy", Script { fail: "touch", ..GOOD });
    let i = spawn("touchy");
    drawn(&i);
    i.post(AT, &[at(Phase::Down, 3), at(Phase::Up, 4)]);
    wait("the notice", || shown(&i).0 == ERROR_RED);
    assert_eq!(shown(&i).1, State::Running);
    wait("the picture's return", || shown(&i).0 != ERROR_RED);
    assert_eq!(shown(&i).0, [2, 2, 2, 255], "the picture rendered after the touches");
    i.post(AT, &[at(Phase::Down, 5)]);
    wait("a further touch", || p.count("touch down 5") == 1);
    assert_eq!(p.count("shutdown"), 0);
    i.shutdown();
}

#[test]
fn a_panic_leaves_only_shutdown() {
    let p = probe("panics", Script { fail: "touch", status: Status::PANIC, ..GOOD });
    let i = spawn("panics");
    drawn(&i);
    i.post(AT, &[at(Phase::Down, 1), at(Phase::Up, 1)]);
    wait("discard", || i.0[0].thread.is_finished());
    assert_eq!(shown(&i), (ERROR_RED.to_vec(), State::Discarded));
    assert_eq!(p.calls()[3..], ["render", "touch down 1", "shutdown"]);
    i.shutdown();
}

#[test]
fn repeated_render_failures_discard_the_instance() {
    let p = probe("no-render", Script { fail: "render", ..GOOD });
    let i = spawn("no-render");
    drawn(&i);
    assert_eq!(shown(&i), (ERROR_RED.to_vec(), State::Running), "one failure is only shown");
    for n in 2..=MAX_RENDER_FAILURES as usize {
        p.request_render();
        wait("another render", || p.count("render") == n);
    }
    wait("discard", || i.0[0].thread.is_finished());
    assert_eq!(shown(&i).1, State::Discarded);
    assert_eq!(p.count("shutdown"), 1);
    i.shutdown();
}

#[test]
fn a_picture_of_the_wrong_size_discards_the_instance() {
    let p = probe("short", Script { short: true, ..GOOD });
    let i = spawn("short");
    wait("discard", || i.0[0].thread.is_finished());
    assert_eq!(shown(&i), (ERROR_RED.to_vec(), State::Discarded));
    assert_eq!(p.count("shutdown"), 1);
    i.shutdown();
}

#[test]
fn only_the_latest_move_is_kept_while_the_instance_is_busy() {
    let p = probe("slow", GOOD);
    let i = spawn("slow");
    drawn(&i);
    p.stick(true);
    i.post(AT, &[at(Phase::Down, 0)]);
    wait("the stuck call", || p.count("touch down") == 1);
    for x in 1..=5 {
        i.post(AT, &[at(Phase::Move, x)]);
    }
    i.post(AT, &[at(Phase::Up, 5), at(Phase::Down, 6)]);
    i.post(AT, &[at(Phase::Move, 7)]);
    i.post(AT, &[at(Phase::Move, 8)]);
    i.post(AT, &[at(Phase::Lost, 8)]);
    p.stick(false);
    wait("all events", || p.count("touch lost") == 1);
    let touches: Vec<_> = p.calls().into_iter().filter(|c| c.starts_with("touch")).collect();
    assert_eq!(touches, ["touch down 0", "touch move 5", "touch up 5", "touch down 6", "touch move 8", "touch lost 8"]);
    i.shutdown();
}

#[test]
fn an_idle_instance_gets_every_held_event() {
    let p = probe("idle", GOOD);
    let i = spawn("idle");
    drawn(&i);
    std::thread::sleep(Duration::from_millis(50));
    i.post(AT, &[at(Phase::Down, 0), at(Phase::Move, 1), at(Phase::Move, 2), at(Phase::Up, 2)]);
    wait("all events", || p.count("touch up") == 1);
    assert_eq!(p.count("touch move"), 2);
    wait("the render after them", || p.count("render") == 2);
    i.shutdown();
}

#[test]
fn renders_follow_the_requested_delay_and_requests() {
    let timed = probe("timed", Script { next_render_ms: 1, ..GOOD });
    let began = Instant::now();
    let i = spawn("timed");
    wait("repeated renders", || timed.count("render") >= 5);
    std::thread::sleep(Duration::from_millis(150));
    let n = timed.count("render") as u128;
    let most = began.elapsed().as_millis() / MIN_RENDER_INTERVAL.as_millis() + 1;
    assert!(n <= most, "no faster than the display: {n} renders, at most {most}");
    i.shutdown();

    let asked = probe("asked", GOOD);
    let i = spawn("asked");
    drawn(&i);
    asked.request_render();
    wait("the requested render", || asked.count("render") == 2);
    i.shutdown();
}

#[test]
fn exit_does_not_wait_forever_for_a_stuck_plugin() {
    let p = probe("stuck", GOOD);
    let i = spawn("stuck");
    drawn(&i);
    p.stick(true);
    i.post(AT, &[at(Phase::Down, 0)]);
    wait("the stuck call", || p.count("touch") == 1);
    let t = Instant::now();
    i.shutdown_within(Duration::from_millis(100));
    assert!(t.elapsed() < PATIENCE / 2);
    assert_eq!(p.count("shutdown"), 0);
    p.stick(false);
    wait("the late shutdown", || p.count("shutdown") == 1);
}

/// Config to instance to app and back: pictures reach the screen, and a tap
/// reaches the plugin.
#[test]
fn a_tap_on_the_screen_reaches_the_configured_instance() {
    let p = probe("whole", GOOD);
    let mut registry = Registry::default();
    let name = Str { ptr: "whole".as_ptr(), len: 5 };
    let descriptor = PluginDescriptor { name, kind: PluginKind::BUTTON, vtable: &TABLE };
    // SAFETY: the descriptor points to static data.
    unsafe { registry.add("test", [0; 4], &descriptor) };
    let cfg = Config::parse(
        "screens:\n  a:\n    sections:\n\
         \x20     - {name: t, width: 100, type: textlabel, text: x}\n\
         \x20     - {name: b, width: 30, plugin: whole, config: {k: v}}\n",
        Path::new("."),
    )
    .unwrap();
    let mut app = App::build(&cfg, &[], &mut NoText).unwrap();
    let text = TextService::start(|| Ok(NoText)).unwrap();
    let mut instances = Instances::start(&cfg, &registry, &[], Path::new("/cfg"), &text);
    instances.wait_until_drawn(PATIENCE);
    instances.refresh(&mut app);
    assert_eq!(app.screen(0)[100 * 4..101 * 4], [1, 1, 1, 255]);

    let down = |x| nexus_rs::touch::Touch { down: true, x, flags: 0 };
    app.touch(0, down(110));
    app.touch(10, nexus_rs::touch::Touch { down: false, x: 0, flags: 0 });
    for touches in app.take_touches() {
        instances.touch(touches);
    }
    wait("the tap", || p.count("touch up") == 1);
    wait("the new picture", || {
        instances.refresh(&mut app);
        app.screen(0)[100 * 4] == 2
    });
    instances.shutdown();
    assert_eq!(
        p.calls(),
        [
            "init",
            "set_config 30x48 0 /cfg k: v",
            "start",
            "render",
            "touch down 10",
            "touch up 10",
            "render",
            "shutdown"
        ]
    );
}

// ---- data sources ----------------------------------------------------------

fn register(registry: &mut Registry, name: &'static str, kind: PluginKind) {
    let vtable = if kind == PluginKind::DATA_SOURCE { &SOURCE_TABLE } else { &TABLE };
    let descriptor = PluginDescriptor { name: str_in(name), kind, vtable };
    // SAFETY: the descriptor points to static data.
    unsafe { registry.add("test", [0; 4], &descriptor) };
}

/// Run a source `s`, polled every 100 ms, and one visual drawing `select`. The
/// visual is instance 0, [`WIDTH`] wide.
fn pipeline(source: &'static str, visual: &'static str, select: &str) -> Instances {
    let mut registry = Registry::default();
    register(&mut registry, source, PluginKind::DATA_SOURCE);
    register(&mut registry, visual, PluginKind::VISUAL);
    let cfg = Config::parse(
        &format!(
            "sources:\n  s: {{plugin: {source}, update-interval: 0.1, config: {{k: v}}}}\n\
             screens:\n  a:\n    sections: [{{name: v, width: {WIDTH}, plugin: {visual}, source: {select}}}]\n"
        ),
        Path::new("."),
    )
    .unwrap();
    assert!(registry.check(&cfg).is_empty());
    let text = TextService::start(|| Ok(NoText)).unwrap();
    Instances::start(&cfg, &registry, &[], Path::new("/cfg"), &text)
}

#[test]
fn a_visual_gets_the_series_it_names_in_order_as_they_are_polled() {
    let source = probe("flow-source", GOOD);
    let visual = probe("flow-visual", GOOD);
    let began = Instant::now();
    let i = pipeline("flow-source", "flow-visual", "[s.count, s]");
    wait("three polls to arrive", || lock(&visual.seen).iter().any(|f| f.len() == 3 && f[0].1.len() >= 3));
    let polls = source.count("poll") as u128;
    assert!(polls <= began.elapsed().as_millis() / 100 + 1, "no faster than the interval: {polls}");
    let seen = lock(&visual.seen).clone();
    let frame = seen.iter().find(|f| f[0].1.len() == 3).expect("the third poll");
    let series = |name: &str, values: [f64; 3]| (name.to_string(), values.to_vec());
    let counted = series("count", [1.0, 2.0, 3.0]);
    assert_eq!(*frame, [counted.clone(), series("total", [10.0, 20.0, 30.0]), counted]);
    i.shutdown();
    assert_eq!(*lock(&source.interval_ms), 100);
    assert_eq!(source.calls()[..5], ["init", "set_config 0x0 0 /cfg k: v", "get_series", "start", "poll"]);
    assert_eq!(visual.calls()[..2], ["init", "set_config 20x48 3 /cfg"]);
    assert_eq!((source.count("shutdown"), visual.count("shutdown")), (1, 1));
}

#[test]
fn a_series_the_source_lacks_flags_the_visual() {
    let source = probe("lack-source", GOOD);
    let visual = probe("lack-visual", GOOD);
    let i = pipeline("lack-source", "lack-visual", "s.bogus");
    wait("discard", || i.0[0].thread.is_finished());
    assert_eq!(shown(&i), (ERROR_RED.to_vec(), State::Discarded));
    assert!(visual.calls().is_empty(), "never created: {:?}", visual.calls());
    wait("the source carrying on", || source.count("poll") >= 2);
    i.shutdown();
}

#[test]
fn a_source_that_cannot_start_flags_its_visuals() {
    for (source_name, visual_name, fail) in [
        ("init-source", "init-visual", "init"),
        ("config-source", "config-visual", "set_config"),
        ("series-source", "series-visual", "get_series"),
        ("start-source", "start-visual", "start"),
    ] {
        let source = probe(source_name, Script { fail, ..GOOD });
        let visual = probe(visual_name, GOOD);
        let i = pipeline(source_name, visual_name, "s");
        wait(fail, || i.0.iter().all(|i| i.thread.is_finished()));
        assert_eq!(shown(&i), (ERROR_RED.to_vec(), State::Discarded), "{fail}");
        assert!(visual.calls().is_empty(), "{fail}: {:?}", visual.calls());
        assert_eq!(source.count("shutdown"), usize::from(fail != "init"), "{fail}");
        assert_eq!(source.count("poll"), 0);
        i.shutdown();
    }
}

#[test]
fn one_failed_poll_is_shown_on_the_visual_for_a_while() {
    let source = probe("blip-source", Script { fail: "poll", times: 1, ..GOOD });
    let visual = probe("blip-visual", GOOD);
    let i = pipeline("blip-source", "blip-visual", "s.total");
    wait("the notice", || i.0[0].mailbox.published() && shown(&i).0 == ERROR_RED);
    assert_eq!(shown(&i).1, State::Running);
    wait("later polls", || source.count("poll") >= 4);
    wait("the picture's return", || shown(&i).0 != ERROR_RED);
    assert_eq!((source.count("shutdown"), visual.count("shutdown")), (0, 0));
    i.shutdown();
}

#[test]
fn a_source_that_keeps_failing_is_discarded_and_its_visuals_with_it() {
    for (source_name, visual_name, script, polls) in [
        ("failing-source", "failing-visual", Script { fail: "poll", ..GOOD }, MAX_POLL_FAILURES),
        ("panic-source", "panic-visual", Script { fail: "poll", status: Status::PANIC, ..GOOD }, 1),
        ("short-source", "short-visual", Script { short: true, ..GOOD }, 1),
    ] {
        let source = probe(source_name, script);
        let visual = probe(visual_name, GOOD);
        let i = pipeline(source_name, visual_name, "s");
        wait(source_name, || i.0.iter().all(|i| i.thread.is_finished()));
        assert_eq!(shown(&i), (ERROR_RED.to_vec(), State::Discarded), "{source_name}");
        assert_eq!(source.count("poll"), polls as usize, "{source_name}");
        assert_eq!(source.count("shutdown"), 1);
        assert_eq!(visual.count("shutdown"), visual.count("init"), "shut down if it was created");
        i.shutdown();
    }
}

#[test]
fn a_visual_waiting_for_a_stuck_source_can_still_be_stopped() {
    let source = probe("mute-source", GOOD);
    source.stick(true);
    let visual = probe("mute-visual", GOOD);
    let i = pipeline("mute-source", "mute-visual", "s");
    wait("the source's init", || source.count("init") == 1);
    assert!(!i.0[0].mailbox.published());
    i.shutdown_within(Duration::from_millis(300));
    assert!(visual.calls().is_empty());
    source.stick(false);
    wait("the late shutdown", || source.count("shutdown") == 1);
    assert_eq!(source.count("poll"), 0, "told to stop before it began");
}

#[test]
fn stacked_visuals_share_a_source_and_draw_on_their_own_rows() {
    probe("shared-source", GOOD);
    let visual = probe("shared-visual", GOOD);
    let mut registry = Registry::default();
    register(&mut registry, "shared-source", PluginKind::DATA_SOURCE);
    register(&mut registry, "shared-visual", PluginKind::VISUAL);
    let cfg = Config::parse(
        "sources:\n  s: {plugin: shared-source}\n\
         screens:\n  a:\n    sections:\n\
         \x20     - name: both\n        width: 30\n        spacing: bottom\n        stack:\n\
         \x20         - {plugin: shared-visual, source: s.total, height: 10}\n\
         \x20         - {plugin: shared-visual, source: s.count, height: 20}\n",
        Path::new("."),
    )
    .unwrap();
    let mut app = App::build(&cfg, &[], &mut NoText).unwrap();
    let text = TextService::start(|| Ok(NoText)).unwrap();
    let mut instances = Instances::start(&cfg, &registry, &[], Path::new("/cfg"), &text);
    assert!(instances.has_sources());
    instances.wait_until_drawn(PATIENCE);
    instances.refresh(&mut app);
    let lit: Vec<bool> = (0..48).map(|y| app.screen(0)[y * 640 * 4] != 0).collect();
    assert_eq!(lit, [vec![false; 18], vec![true; 30]].concat());
    instances.shutdown();
    let mut sizes: Vec<String> = visual.calls().into_iter().filter(|c| c.starts_with("set_config")).collect();
    sizes.sort();
    assert_eq!(sizes, ["set_config 30x10 1 /cfg", "set_config 30x20 1 /cfg"]);
}
