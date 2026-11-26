//! Instances driven by a stand-in plugin, through the same C ABI as real ones.

use std::sync::{Arc, Condvar, Mutex};

use nexus_plugin_api::{Host, Instance, PluginDescriptor, SeriesInfo};

use super::*;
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
    /// The call that returns `status`: `init`, `set_config`, `start`,
    /// `touch` or `render`.
    fail: &'static str,
    status: Status,
    next_render_ms: u32,
    /// Return one byte too few from `render`.
    short: bool,
}

const GOOD: Script = Script { fail: "", status: Status::ERROR, next_render_ms: 0, short: false };

/// What a test sees of its plugin, found by the plugin's name.
struct Probe {
    name: &'static str,
    script: Script,
    calls: Mutex<Vec<String>>,
    /// While true, `touch` does not return.
    stuck: Mutex<bool>,
    released: Condvar,
    host: Mutex<Option<usize>>,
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

    /// Ask for a render from this (foreign) thread.
    fn request_render(&self) {
        let host = lock(&self.host).expect("init ran") as *const Host;
        // SAFETY: a `Host` is never freed.
        unsafe { ((*host).request_render)((*host).context) };
    }

    /// Record `call`, and fail it if the script says to.
    fn answer(&self, call: &str, record: String, error: *mut ErrorBuffer) -> Status {
        lock(&self.calls).push(record);
        if self.script.fail != call {
            return Status::OK;
        }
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
        let state = Box::new(Fake { probe, width: 0, pixels: Vec::new(), renders: 0 });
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
    s.probe.answer("set_config", record.trim_end().to_string(), error)
}

unsafe extern "C" fn get_series(_: *mut Instance, _: *mut Slice<SeriesInfo>, _: *mut ErrorBuffer) -> Status {
    Status::ERROR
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
    let mut stuck = lock(&probe.stuck);
    while *stuck {
        stuck = probe.released.wait(stuck).unwrap();
    }
    status
}

unsafe extern "C" fn render(
    i: *mut Instance,
    _: *const RenderInput,
    out: *mut RenderOutput,
    error: *mut ErrorBuffer,
) -> Status {
    let s = unsafe { state(i) };
    s.renders = s.renders.wrapping_add(1);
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
const AT: SectionId = SectionId { screen: 0, section: 0 };
const NOTICE_IN_TESTS: Duration = Duration::from_millis(500);
/// Far longer than anything takes, so that a busy machine cannot fail a test.
const PATIENCE: Duration = Duration::from_secs(20);

fn spawn(name: &'static str) -> Instances {
    let setup = Setup {
        at: format!("test '{name}'"),
        plugin: name.into(),
        vtable: TABLE,
        width: WIDTH,
        yaml: "a: 1".into(),
        base_dir: "/cfg".into(),
        notice: NOTICE_IN_TESTS,
    };
    let text = TextService::start(|| Ok(NoText)).unwrap();
    Instances(vec![Running::spawn(AT, true, setup, text).unwrap()])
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
