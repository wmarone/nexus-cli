//! The real-time loop: read touch, update the app, send a frame when the
//! picture changed.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use nexus_rs::touch::Touch;

use crate::app::{App, Effect};

/// Frames go out at most this often (about 33 per second, the rate the
/// device has been seen to keep up with).
pub const MIN_FRAME_INTERVAL: Duration = Duration::from_millis(30);
/// How long to wait for touch when there is nothing to draw. Bounds how
/// late a stop request or a missed lift is noticed.
const IDLE_POLL: Duration = Duration::from_millis(50);

/// What the loop needs from the hardware.
pub trait Device {
    type Error;
    /// Next touch report, `Ok(None)` if none arrived within `timeout_ms`.
    fn read_touch(&mut self, timeout_ms: u32) -> Result<Option<Touch>, Self::Error>;
    fn send_frame(&mut self, frame: &[u8]) -> Result<(), Self::Error>;
}

/// Run until `stop` is set. The frame being sent is always finished first.
/// Frames are sent only when the picture changed, so a static screen costs
/// nothing after the first one.
///
/// One thread does everything: touch reports that arrive while a frame is
/// being written wait in the OS queue and are read right after.
pub fn run<D: Device>(
    app: &mut App,
    dev: &mut D,
    stop: &AtomicBool,
    on_effect: &mut dyn FnMut(Effect),
) -> Result<(), D::Error> {
    let start = Instant::now();
    let ms = |t: Instant| t.duration_since(start).as_millis() as u64;
    let mut next_send = start;

    while !stop.load(Ordering::Relaxed) {
        // Wait for touch, but no longer than until the next frame is due.
        let now = Instant::now();
        let wait = if app.is_dirty() || app.animating() { next_send.saturating_duration_since(now) } else { IDLE_POLL };
        // Round up so the wait never ends a hair early and spins.
        let mut got = dev.read_touch(wait.as_micros().div_ceil(1000) as u32)?;
        while let Some(t) = got {
            app.touch(ms(Instant::now()), t);
            got = dev.read_touch(0)?; // whatever else is already queued
        }
        app.tick(ms(Instant::now()));
        for e in app.take_effects() {
            on_effect(e);
        }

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
    use crate::config::Config;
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

    fn app() -> App {
        let c = Config::parse(
            "screens:\n  a:\n    sections:\n      - {name: A, width: 100, type: button, action: run, target: 'echo hi'}\n",
            Path::new("."),
        )
        .unwrap();
        App::build(&c, &mut NoText).unwrap()
    }

    fn touch(down: bool, x: u16) -> Option<Touch> {
        Some(Touch { down, x, flags: 0 })
    }

    #[test]
    fn static_screen_is_sent_exactly_once() {
        let stop = AtomicBool::new(false);
        let mut dev = Fake { script: VecDeque::new(), sent: vec![], idle_polls: 0, stop: &stop, fail_send: false };
        run(&mut app(), &mut dev, &stop, &mut |_| {}).unwrap();
        assert_eq!(dev.sent.len(), 1);
    }

    #[test]
    fn a_tap_sends_the_pressed_and_released_pictures_and_fires_once() {
        let stop = AtomicBool::new(false);
        // The first reads are consumed in one drain, so give the loop a pause
        // between press and release by interleaving idle (None) reads.
        let script = VecDeque::from([touch(true, 50), None, touch(false, 0), None]);
        let mut dev = Fake { script, sent: vec![], idle_polls: 0, stop: &stop, fail_send: false };
        let mut effects = Vec::new();
        run(&mut app(), &mut dev, &stop, &mut |e| effects.push(e)).unwrap();
        assert_eq!(effects, [Effect::Run("echo hi".into())]);
        assert!(dev.sent.len() >= 2, "sent {}", dev.sent.len());
        let rest = app().frame_if_changed().unwrap().to_vec();
        assert!(dev.sent.last() == Some(&rest), "ends back at the resting picture");
        assert!(dev.sent.first() != Some(&rest), "the pressed picture was shown");
    }

    #[test]
    fn frames_are_not_sent_faster_than_the_limit() {
        let stop = AtomicBool::new(false);
        // Press and release back to back: the loop sees the final state only
        // if it has not had time to send the pressed picture in between.
        let script = VecDeque::from([touch(true, 50), touch(false, 0)]);
        let mut dev = Fake { script, sent: vec![], idle_polls: 0, stop: &stop, fail_send: false };
        run(&mut app(), &mut dev, &stop, &mut |_| {}).unwrap();
        assert!(dev.sent.len() <= 2);
    }

    #[test]
    fn send_errors_stop_the_loop() {
        let stop = AtomicBool::new(false);
        let mut dev = Fake { script: VecDeque::new(), sent: vec![], idle_polls: 0, stop: &stop, fail_send: true };
        assert_eq!(run(&mut app(), &mut dev, &stop, &mut |_| {}), Err("send failed"));
    }

    #[test]
    fn stop_flag_ends_the_loop_promptly() {
        let stop = AtomicBool::new(true);
        let mut dev = Fake { script: VecDeque::new(), sent: vec![], idle_polls: 0, stop: &stop, fail_send: false };
        let t0 = Instant::now();
        run(&mut app(), &mut dev, &stop, &mut |_| {}).unwrap();
        assert!(t0.elapsed() < Duration::from_millis(200));
        assert!(dev.sent.is_empty());
    }
}
