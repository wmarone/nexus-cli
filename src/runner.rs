//! The real-time loop: read touch, update the app, take in anything new from
//! outside it, and send a frame when the picture changed.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use nexus_rs::touch::Touch;

use crate::app::{App, Touches};

/// Frames go out at most this often (about 33 per second, the rate the
/// device has been seen to keep up with).
pub const MIN_FRAME_INTERVAL: Duration = Duration::from_millis(30);
/// How long to wait for touch when there is nothing to draw. Bounds how
/// late a stop request or a missed lift is noticed.
pub const IDLE_POLL: Duration = Duration::from_millis(50);

/// What the loop needs from the hardware.
pub trait Device {
    type Error;
    /// Next touch report, `Ok(None)` if none arrived within `timeout_ms`.
    fn read_touch(&mut self, timeout_ms: u32) -> Result<Option<Touch>, Self::Error>;
    fn send_frame(&mut self, frame: &[u8]) -> Result<(), Self::Error>;
}

/// What surrounds the app: it carries out the app's requests and brings it
/// news. Neither method may block.
pub trait Outside {
    /// Pass touch events on to a plugin.
    fn touch(&mut self, touches: Touches);
    /// Give the app anything new, such as plugin pictures.
    fn refresh(&mut self, _app: &mut App) {}
    /// The longest wait for touch when there is nothing to draw.
    fn idle_poll(&self) -> Duration {
        IDLE_POLL
    }
}

/// Run until `stop` is set. The frame being sent is always finished first.
/// Frames are sent only when the picture changed, so a static screen costs
/// nothing after the first one.
///
/// This thread does all the device work: touch reports that arrive while a
/// frame is being written wait in the OS queue and are read right after.
pub fn run<D: Device>(
    app: &mut App,
    dev: &mut D,
    stop: &AtomicBool,
    outside: &mut dyn Outside,
) -> Result<(), D::Error> {
    let start = Instant::now();
    let ms = |t: Instant| t.duration_since(start).as_millis() as u64;
    let mut next_send = start;

    while !stop.load(Ordering::Relaxed) {
        // Wait for touch, but no longer than until the next frame is due.
        let now = Instant::now();
        let busy = app.is_dirty() || app.animating();
        let wait = if busy { next_send.saturating_duration_since(now) } else { outside.idle_poll() };
        // Round up so the wait never ends a hair early and spins.
        let mut got = dev.read_touch(wait.as_micros().div_ceil(1000) as u32)?;
        while let Some(t) = got {
            app.touch(ms(Instant::now()), t);
            got = dev.read_touch(0)?; // whatever else is already queued
        }
        app.tick(ms(Instant::now()));
        for touches in app.take_touches() {
            outside.touch(touches);
        }
        outside.refresh(app);

        let now = Instant::now();
        if now >= next_send {
            if let Some(frame) = app.frame_if_changed() {
                dev.send_frame(frame)?;
                next_send = now + MIN_FRAME_INTERVAL;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{Phase, PluginTouch};
    use crate::config::{Config, SectionId};
    use crate::error::PlatformError;
    use crate::text::{TextLayer, TextRasterizer, TextStyle};
    use std::collections::VecDeque;
    use std::path::Path;

    struct NoText;
    impl TextRasterizer for NoText {
        fn draw(&mut self, _: &str, _: &TextStyle) -> Result<TextLayer, PlatformError> {
            Ok(TextLayer::transparent())
        }
    }

    /// Scripted touch reports; stops the loop once the script and a few
    /// idle polls have gone by.
    struct Fake<'a> {
        script: VecDeque<Option<Touch>>,
        sent: Vec<Vec<u8>>,
        idle_polls: u32,
        stop: &'a AtomicBool,
        fail_send: bool,
    }

    impl Device for Fake<'_> {
        type Error = &'static str;
        fn read_touch(&mut self, timeout_ms: u32) -> Result<Option<Touch>, &'static str> {
            if let Some(next) = self.script.pop_front() {
                return Ok(next);
            }
            std::thread::sleep(Duration::from_millis(timeout_ms.clamp(1, 5) as u64));
            self.idle_polls += 1;
            if self.idle_polls > 10 {
                self.stop.store(true, Ordering::Relaxed);
            }
            Ok(None)
        }
        fn send_frame(&mut self, f: &[u8]) -> Result<(), &'static str> {
            if self.fail_send {
                return Err("send failed");
            }
            self.sent.push(f.to_vec());
            Ok(())
        }
    }

    const SECTION: SectionId = SectionId { screen: 0, section: 0 };

    /// A plugin that answers its first touches with a new picture, or with
    /// `restless` has a new one every time round the loop.
    #[derive(Default)]
    struct Plugin {
        got: Vec<PluginTouch>,
        restless: bool,
        pictures: u8,
    }
    impl Outside for Plugin {
        fn touch(&mut self, touches: Touches) {
            assert_eq!(touches.to, SECTION);
            self.got.extend(touches.events);
        }
        fn refresh(&mut self, app: &mut App) {
            if self.restless || (self.pictures == 0 && !self.got.is_empty()) {
                self.pictures = self.pictures.wrapping_add(1);
                app.show_plugin(SECTION, &picture(self.pictures), true);
            }
        }
    }

    fn picture(shade: u8) -> Vec<u8> {
        [shade, shade, shade, 255].repeat(100 * 48)
    }

    fn app() -> App {
        let c = Config::parse(
            "screens:\n  a:\n    sections:\n      - {name: A, width: 100, plugin: p}\n",
            Path::new("."),
        )
        .unwrap();
        let mut app = App::build(&c, &[], &mut NoText).unwrap();
        app.show_plugin(SECTION, &picture(0), true);
        app
    }

    fn touch(down: bool, x: u16) -> Option<Touch> {
        Some(Touch { down, x, flags: 0 })
    }

    #[test]
    fn static_screen_is_sent_exactly_once() {
        let stop = AtomicBool::new(false);
        let mut dev = Fake { script: VecDeque::new(), sent: vec![], idle_polls: 0, stop: &stop, fail_send: false };
        run(&mut app(), &mut dev, &stop, &mut Plugin::default()).unwrap();
        assert_eq!(dev.sent.len(), 1);
    }

    #[test]
    fn a_tap_reaches_the_plugin_and_its_new_picture_is_sent() {
        let stop = AtomicBool::new(false);
        let script = VecDeque::from([touch(true, 50), None, touch(false, 0), None]);
        let mut dev = Fake { script, sent: vec![], idle_polls: 0, stop: &stop, fail_send: false };
        let mut plugin = Plugin::default();
        run(&mut app(), &mut dev, &stop, &mut plugin).unwrap();
        let got: Vec<_> = plugin.got.iter().map(|t| (t.phase, t.x)).collect();
        assert_eq!(got, [(Phase::Down, 50), (Phase::Up, 50)]);
        assert_eq!(dev.sent.len(), 2);
        assert_eq!(dev.sent[1][..4], [1, 1, 1, 255]);
    }

    #[test]
    fn frames_are_not_sent_faster_than_the_limit() {
        let stop = AtomicBool::new(false);
        let mut dev = Fake { script: VecDeque::new(), sent: vec![], idle_polls: 0, stop: &stop, fail_send: false };
        let mut plugin = Plugin { restless: true, ..Plugin::default() };
        let began = Instant::now();
        run(&mut app(), &mut dev, &stop, &mut plugin).unwrap();
        let most = began.elapsed().as_millis() / MIN_FRAME_INTERVAL.as_millis() + 1;
        assert!(dev.sent.len() as u128 <= most, "sent {}, at most {most}", dev.sent.len());
        assert!(usize::from(plugin.pictures) > dev.sent.len(), "pictures outpaced frames");
    }

    #[test]
    fn send_errors_stop_the_loop() {
        let stop = AtomicBool::new(false);
        let mut dev = Fake { script: VecDeque::new(), sent: vec![], idle_polls: 0, stop: &stop, fail_send: true };
        assert_eq!(run(&mut app(), &mut dev, &stop, &mut Plugin::default()), Err("send failed"));
    }

    #[test]
    fn stop_flag_ends_the_loop_promptly() {
        let stop = AtomicBool::new(true);
        let mut dev = Fake { script: VecDeque::new(), sent: vec![], idle_polls: 0, stop: &stop, fail_send: false };
        let t0 = Instant::now();
        run(&mut app(), &mut dev, &stop, &mut Plugin::default()).unwrap();
        assert!(t0.elapsed() < Duration::from_millis(200));
        assert!(dev.sent.is_empty());
    }
}
