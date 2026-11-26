//! Running plugin instances: one thread each, which makes every call to its
//! instance. The main loop only posts touch events and picks up pictures, so
//! it never waits on a plugin.
//!
//! A thread publishes each picture its plugin draws. When something goes
//! wrong, the same thread publishes the error picture instead.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use nexus_plugin_api as api;
use nexus_plugin_api::{
    ErrorBuffer, InstanceConfig, MAX_HEIGHT, PluginKind, PluginVTable, RenderInput, RenderOutput, Slice, Status,
    Str, TouchEvent, TouchPhase,
};

use crate::app::{App, Phase, PluginTouch, Touches};
use crate::config::{Config, Kind, SectionId};
use crate::host::{self, TextService};
use crate::plugins::{Flag, Place, Registry};
use crate::{render, runner};

/// Shortest time between two renders that no touch asked for. The display
/// takes no more frames than this.
const MIN_RENDER_INTERVAL: Duration = runner::MIN_FRAME_INTERVAL;
/// How long an error that leaves an instance usable stays on the display.
const NOTICE: Duration = Duration::from_secs(3);
/// This many failed renders in a row and the instance is discarded.
const MAX_RENDER_FAILURES: u32 = 3;
/// How long to wait at exit for instances to shut down.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(2);
/// How long the main loop may wait for touch while instances are running, so
/// that new pictures show promptly.
const IDLE_POLL: Duration = Duration::from_millis(15);
/// Room for a plugin's error message, in bytes.
const ERROR_BYTES: usize = 1024;

// --------------------------------------------------------------------- mailbox

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    /// Not yet drawn.
    #[default]
    Starting,
    Running,
    Discarded,
}

#[derive(Default)]
struct Inbox {
    touches: VecDeque<PluginTouch>,
    render_requested: bool,
    stop: bool,
    /// The thread is in a plugin call, or about to make one.
    busy: bool,
}

#[derive(Default)]
struct Outbox {
    /// Premultiplied BGRA, the section's width x 48.
    picture: Vec<u8>,
    /// Counts publications; 0 means nothing yet.
    generation: u64,
    state: State,
}

/// What the main loop and an instance's thread share. Locks are only held to
/// copy data in or out, never across a plugin call.
#[derive(Default)]
pub struct Mailbox {
    inbox: Mutex<Inbox>,
    wake: Condvar,
    outbox: Mutex<Outbox>,
}

/// A panic while a lock was held leaves nothing half done here.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What an instance's thread should do next.
struct Work {
    touches: Vec<PluginTouch>,
    render: bool,
}

impl Mailbox {
    /// Queue touch events. While the instance is busy only the latest move is
    /// kept; other events are all delivered, in order.
    pub fn post(&self, events: &[PluginTouch]) {
        let mut inbox = lock(&self.inbox);
        for &event in events {
            let replace = inbox.busy
                && event.phase == Phase::Move
                && inbox.touches.back().is_some_and(|last| last.phase == Phase::Move);
            if replace {
                inbox.touches.pop_back();
            }
            inbox.touches.push_back(event);
        }
        self.wake.notify_one();
    }

    pub fn request_render(&self) {
        lock(&self.inbox).render_requested = true;
        self.wake.notify_one();
    }

    fn stop(&self) {
        lock(&self.inbox).stop = true;
        self.wake.notify_one();
    }

    /// Wait for something to do, or `None` once told to stop. A touch is
    /// rendered at once. A requested or timed (`due`) render waits until
    /// `earliest`. Returns with nothing to do when `expiry` arrives.
    fn next_work(&self, due: Option<Instant>, earliest: Instant, expiry: Option<Instant>) -> Option<Work> {
        let mut inbox = lock(&self.inbox);
        inbox.busy = false;
        loop {
            if inbox.stop {
                return None;
            }
            let now = Instant::now();
            let timed = due.is_some_and(|d| d <= now);
            let render = !inbox.touches.is_empty() || ((inbox.render_requested || timed) && now >= earliest);
            if render || expiry.is_some_and(|e| e <= now) {
                inbox.busy = true;
                if render {
                    inbox.render_requested = false;
                }
                return Some(Work { touches: inbox.touches.drain(..).collect(), render });
            }
            let next_render = match due {
                _ if inbox.render_requested => Some(earliest),
                Some(d) => Some(d.max(earliest)),
                None => None,
            };
            let until = [next_render, expiry].into_iter().flatten().min();
            inbox = match until {
                Some(t) => {
                    let wait = t.saturating_duration_since(now);
                    self.wake.wait_timeout(inbox, wait).unwrap_or_else(PoisonError::into_inner).0
                }
                None => self.wake.wait(inbox).unwrap_or_else(PoisonError::into_inner),
            };
        }
    }

    fn publish(&self, picture: &[u8], state: State) {
        let mut out = lock(&self.outbox);
        out.picture.clear();
        out.picture.extend_from_slice(picture);
        out.state = state;
        out.generation += 1;
    }

    /// Call `f` with the picture if there is a newer one than `seen`.
    fn collect(&self, seen: &mut u64, f: impl FnOnce(&[u8], State)) {
        let out = lock(&self.outbox);
        if out.generation != *seen {
            *seen = out.generation;
            f(&out.picture, out.state);
        }
    }

    fn published(&self) -> bool {
        lock(&self.outbox).generation > 0
    }
}

// ---------------------------------------------------------------------- worker

/// Why a plugin call did not succeed.
#[derive(Debug)]
enum Failure {
    /// The plugin reported an error, and can still be used.
    Error(String),
    /// Only `shutdown` may be called now, or the plugin broke the interface.
    Fatal(String),
}

impl Failure {
    fn message(self) -> String {
        match self {
            Failure::Error(m) | Failure::Fatal(m) => m,
        }
    }
}

/// Run a plugin call that reports failure through a status and message.
fn call(f: impl FnOnce(*mut ErrorBuffer) -> Status) -> Result<(), Failure> {
    let mut bytes = [0u8; ERROR_BYTES];
    let mut buffer = ErrorBuffer { data: bytes.as_mut_ptr(), capacity: bytes.len(), len: 0 };
    let status = f(&mut buffer);
    if status == Status::OK {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&bytes[..buffer.len.min(ERROR_BYTES)]).into_owned();
    let said = if said.is_empty() { "no error message".to_string() } else { said };
    Err(match status {
        Status::ERROR => Failure::Error(said),
        Status::PANIC => Failure::Fatal(said),
        Status(other) => Failure::Fatal(format!("unknown status {other}: {said}")),
    })
}

/// A function the registry has already checked is there.
fn required<F>(f: Option<F>, name: &str) -> Result<F, Failure> {
    f.ok_or_else(|| Failure::Fatal(format!("the plugin has no {name}")))
}

fn str_of(s: &str) -> Str {
    Str { ptr: s.as_ptr(), len: s.len() }
}

/// Everything needed to create one instance.
struct Setup {
    /// `screen 'a', section 'b'`.
    at: String,
    plugin: String,
    vtable: PluginVTable,
    width: u32,
    yaml: String,
    base_dir: String,
    /// How long a [`NOTICE`] stays; shortened by tests.
    notice: Duration,
}

struct Worker {
    setup: Setup,
    mailbox: Arc<Mailbox>,
    text: TextService,
    /// The last picture the plugin drew; transparent until it has.
    picture: Vec<u8>,
    /// An error picture to show instead, until the given time.
    notice: Option<(Instant, Vec<u8>)>,
}

impl Worker {
    fn new(setup: Setup, mailbox: Arc<Mailbox>, text: TextService) -> Worker {
        let picture = vec![0; setup.width as usize * MAX_HEIGHT as usize * 4];
        lock(&mailbox.inbox).busy = true;
        Worker { setup, mailbox, text, picture, notice: None }
    }

    /// The instance's whole life.
    fn run(mut self) {
        let instance = match self.init() {
            Ok(instance) => instance,
            // Nothing was created, so there is nothing to shut down.
            Err(e) => return self.discard(&format!("cannot start: {}", e.message())),
        };
        let ended = self.start(instance).map_err(|e| format!("cannot start: {}", e.message()));
        let ended = ended.and_then(|()| self.serve(instance));
        // Show the failure first: `shutdown` may take a while.
        if let Err(message) = ended {
            self.discard(&message);
        }
        if let Some(shutdown) = self.setup.vtable.shutdown {
            // SAFETY: `instance` came from `init`, and this is its last call.
            unsafe { shutdown(instance) };
        }
    }

    fn init(&mut self) -> Result<*mut api::Instance, Failure> {
        let init = required(self.setup.vtable.init, "init")?;
        let host = host::services(self.text.clone(), self.mailbox.clone());
        let mut instance = std::ptr::null_mut();
        // SAFETY: the name and `instance` are valid for the call, and `host`
        // is never freed. Every call for this instance is made on this thread.
        call(|e| unsafe { init(str_of(&self.setup.plugin), host, &mut instance, e) })?;
        if instance.is_null() {
            return Err(Failure::Fatal("init returned no instance".into()));
        }
        Ok(instance)
    }

    fn start(&mut self, instance: *mut api::Instance) -> Result<(), Failure> {
        let set_config = required(self.setup.vtable.set_config, "set_config")?;
        let start = required(self.setup.vtable.start, "start")?;
        let config = InstanceConfig {
            yaml: str_of(&self.setup.yaml),
            base_dir: str_of(&self.setup.base_dir),
            width: self.setup.width,
            height: MAX_HEIGHT,
            update_interval_ms: 0,
            series: Slice { ptr: std::ptr::null(), len: 0 },
        };
        // SAFETY: `instance` is live, and `config` outlives the call.
        call(|e| unsafe { set_config(instance, &config, e) })?;
        // SAFETY: `instance` is live.
        call(|e| unsafe { start(instance, e) })
    }

    /// Deliver touches and render until told to stop. An error means the
    /// instance is to be discarded.
    fn serve(&mut self, instance: *mut api::Instance) -> Result<(), String> {
        self.mailbox.request_render(); // it has just started
        let mut due = None;
        let mut earliest = Instant::now();
        let mut state = State::Starting;
        let mut failed_renders = 0;
        loop {
            let expiry = self.notice.as_ref().map(|(until, _)| *until);
            let Some(work) = self.mailbox.next_work(due, earliest, expiry) else { return Ok(()) };
            let expired = expiry.is_some_and(|until| until <= Instant::now());
            if expired {
                self.notice = None;
            }
            for touch in work.touches {
                match self.touch(instance, touch) {
                    Ok(()) => {}
                    Err(Failure::Error(m)) => self.notify(&format!("touch failed: {m}")),
                    Err(Failure::Fatal(m)) => return Err(format!("touch failed: {m}")),
                }
            }
            if work.render {
                let started = Instant::now();
                earliest = started + MIN_RENDER_INTERVAL;
                due = None;
                match self.render(instance) {
                    Ok(next_ms) => {
                        failed_renders = 0;
                        if next_ms > 0 {
                            // From now, not `started`: the plugin counted from
                            // during the call.
                            due = Some(Instant::now() + Duration::from_millis(next_ms.into()));
                        }
                    }
                    Err(Failure::Error(m)) => {
                        failed_renders += 1;
                        if failed_renders >= MAX_RENDER_FAILURES {
                            return Err(format!("render failed {failed_renders} times in a row: {m}"));
                        }
                        self.notify(&format!("render failed: {m}"));
                    }
                    Err(Failure::Fatal(m)) => return Err(format!("render failed: {m}")),
                }
                state = State::Running;
            }
            if work.render || expired {
                let shown = self.notice.as_ref().map_or(&self.picture, |(_, picture)| picture);
                self.mailbox.publish(shown, state);
            }
        }
    }

    fn touch(&mut self, instance: *mut api::Instance, touch: PluginTouch) -> Result<(), Failure> {
        let f = required(self.setup.vtable.touch, "touch")?;
        let phase = match touch.phase {
            Phase::Down => TouchPhase::DOWN,
            Phase::Move => TouchPhase::MOVE,
            Phase::Up => TouchPhase::UP,
            Phase::Lost => TouchPhase::LOST,
        };
        // SAFETY: `instance` is live.
        call(|e| unsafe { f(instance, TouchEvent { x: touch.x, phase }, e) })
    }

    /// Render and copy the picture. Returns the delay the plugin asked for.
    fn render(&mut self, instance: *mut api::Instance) -> Result<u32, Failure> {
        let render = required(self.setup.vtable.render, "render")?;
        let input = RenderInput { series: Slice { ptr: std::ptr::null(), len: 0 } };
        let mut output = RenderOutput { pixels: std::ptr::null(), len: 0, next_render_ms: 0 };
        // SAFETY: `instance` is live; `input` and `output` outlive the call.
        call(|e| unsafe { render(instance, &input, &mut output, e) })?;
        if output.pixels.is_null() || output.len != self.picture.len() {
            return Err(Failure::Fatal(format!(
                "returned {} bytes, expected {}",
                if output.pixels.is_null() { 0 } else { output.len },
                self.picture.len()
            )));
        }
        // SAFETY: the plugin keeps `len` bytes valid until the next call.
        let pixels = unsafe { std::slice::from_raw_parts(output.pixels, output.len) };
        self.picture.copy_from_slice(pixels);
        Ok(output.next_render_ms)
    }

    fn log(&self, message: &str) {
        eprintln!("nexus-cli: warning: {}: plugin '{}': {message}", self.setup.at, self.setup.plugin);
    }

    fn error_picture(&mut self, message: &str) -> Vec<u8> {
        let note = format!("{}: {message}", self.setup.plugin);
        render::failure(self.setup.width as usize, &note, &mut self.text)
    }

    /// Report an error that leaves the instance usable.
    fn notify(&mut self, message: &str) {
        self.log(message);
        let picture = self.error_picture(message);
        self.notice = Some((Instant::now() + self.setup.notice, picture));
    }

    /// Report the error that ends the instance.
    fn discard(&mut self, message: &str) {
        self.log(&format!("{message} (discarded)"));
        let picture = self.error_picture(message);
        self.mailbox.publish(&picture, State::Discarded);
    }
}

// ------------------------------------------------------------------- instances

struct Running {
    id: SectionId,
    at: String,
    interactive: bool,
    mailbox: Arc<Mailbox>,
    /// The newest publication the app has been given.
    seen: u64,
    thread: JoinHandle<()>,
}

/// Every instance the config asked for.
#[derive(Default)]
pub struct Instances(Vec<Running>);

impl Instances {
    /// Start an instance for each plugin section that is not flagged.
    /// `base_dir` is the config file's folder. Returns without waiting for
    /// any plugin.
    pub fn start(cfg: &Config, registry: &Registry, flags: &[Flag], base_dir: &Path, text: &TextService) -> Instances {
        let mut running = Vec::new();
        for (screen_index, screen) in cfg.screens.iter().enumerate() {
            for (section_index, section) in screen.sections.iter().enumerate() {
                let Kind::Plugin(wanted) = &section.kind else { continue };
                let place = Place::Section { screen: screen.name.clone(), section: section.name.clone() };
                if flags.iter().any(|f| f.place == place) {
                    continue;
                }
                let Some(plugin) = registry.get(&wanted.plugin) else { continue };
                let setup = Setup {
                    at: format!("screen '{}', section '{}'", screen.name, section.name),
                    plugin: plugin.name.clone(),
                    vtable: plugin.vtable,
                    width: section.width,
                    yaml: wanted.config.clone(),
                    base_dir: base_dir.to_string_lossy().into_owned(),
                    notice: NOTICE,
                };
                let id = SectionId { screen: screen_index, section: section_index };
                let interactive = matches!(plugin.kind, PluginKind::BUTTON | PluginKind::SCROLL_BAR);
                let at = setup.at.clone();
                match Running::spawn(id, interactive, setup, text.clone()) {
                    Ok(instance) => running.push(instance),
                    Err(e) => eprintln!("nexus-cli: warning: {at}: cannot start a thread: {e}"),
                }
            }
        }
        Instances(running)
    }

    pub fn post(&self, to: SectionId, events: &[PluginTouch]) {
        if let Some(instance) = self.0.iter().find(|i| i.id == to) {
            instance.mailbox.post(events);
        }
    }

    /// Give the app every picture published since the last call.
    pub fn deliver(&mut self, app: &mut App) {
        for i in &mut self.0 {
            i.mailbox.collect(&mut i.seen, |picture, state| {
                app.show_plugin(i.id, picture, i.interactive && state == State::Running);
            });
        }
    }

    /// Wait until every instance has drawn or failed, at most `timeout`.
    pub fn wait_until_drawn(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline && self.0.iter().any(|i| !i.mailbox.published()) {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Shut every instance down. One stuck in a call is left behind after
    /// [`SHUTDOWN_WAIT`], to end with the process.
    pub fn shutdown(self) {
        self.shutdown_within(SHUTDOWN_WAIT);
    }

    fn shutdown_within(self, wait: Duration) {
        for i in &self.0 {
            i.mailbox.stop();
        }
        let deadline = Instant::now() + wait;
        for i in self.0 {
            while !i.thread.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            if i.thread.is_finished() {
                let _ = i.thread.join();
            } else {
                eprintln!("nexus-cli: warning: {}: the plugin did not shut down in time", i.at);
            }
        }
    }
}

impl Running {
    fn spawn(id: SectionId, interactive: bool, setup: Setup, text: TextService) -> std::io::Result<Running> {
        let mailbox = Arc::new(Mailbox::default());
        let at = setup.at.clone();
        let worker = Worker::new(setup, mailbox.clone(), text);
        let thread = std::thread::Builder::new().name(format!("plugin {}.{}", id.screen, id.section));
        let thread = thread.spawn(move || worker.run())?;
        Ok(Running { id, at, interactive, mailbox, seen: 0, thread })
    }
}

impl runner::Outside for Instances {
    fn touch(&mut self, touches: Touches) {
        self.post(touches.to, &touches.events);
    }

    fn refresh(&mut self, app: &mut App) {
        self.deliver(app);
    }

    fn idle_poll(&self) -> Duration {
        if self.0.is_empty() { runner::IDLE_POLL } else { IDLE_POLL }
    }
}

#[cfg(test)]
mod tests;
