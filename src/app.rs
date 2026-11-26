//! The running display: which screen is showing, what the finger is doing,
//! and the one buffer that gets sent to the device.
//!
//! This is a pure state machine. The caller feeds it touch reports, plugin
//! pictures and the time, and asks for a frame when something changed, so it
//! runs the same with or without hardware.
//!
//! Every gesture has one owner: the application, which moves between screens,
//! or a plugin instance. On a plugin's interactive section the reports are
//! held until the owner is clear.
//!
//! Memory: one 640x48 buffer per screen (the screen at rest), one for the
//! frame being sent.

use nexus_rs::screen::{NEXUS_FRAME_BYTES, NEXUS_HEIGHT, NEXUS_WIDTH};
use nexus_rs::touch::Touch;

use crate::config::{Config, ItemId, Kind};
use crate::error::PlatformError;
use crate::framebuffer::{self, Rect};
use crate::plugins::Flag;
use crate::render;
use crate::text::TextRasterizer;

/// A finger that moves further than this from where it landed is dragging.
/// Matches the library's tap/drag threshold.
const DRAG_PX: i32 = 16;
/// How long reports on a plugin's interactive section are held, unless the
/// finger lifts first.
pub const HOLD_MS: u64 = 100;
/// No report for this long while a finger is down means a lift was missed.
pub const STALE_MS: u64 = 300;
/// A release faster than this (px per ms) is a flick: it changes screen
/// however short the drag was.
const FLICK_PX_PER_MS: f32 = 0.4;
/// Velocity is measured over the last this-many ms of the drag.
const VELOCITY_WINDOW_MS: u64 = 100;
/// A slow release changes screen once the content has moved past half.
const HALF: i32 = NEXUS_WIDTH as i32 / 2;
/// Longest settle animation (a full screen's travel); shorter trips scale
/// down to `MIN_SETTLE_MS`.
const SETTLE_MS: f32 = 180.0;
const MIN_SETTLE_MS: f32 = 70.0;
/// With one screen there is nowhere to go: the content follows the finger
/// with resistance, at most this far, and springs back.
const BOUNCE_MAX_PX: f32 = 24.0;
const BOUNCE_SOFTNESS_PX: f32 = 120.0;

/// Touch events for a plugin instance, oldest first.
#[derive(Debug, PartialEq, Eq)]
pub struct Touches {
    pub to: ItemId,
    pub events: Vec<PluginTouch>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Down,
    Move,
    Up,
    /// The gesture ended without a detected lift.
    Lost,
}

/// One touch event for a plugin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PluginTouch {
    pub phase: Phase,
    /// Pixels from the section's left edge; may fall outside the section.
    pub x: i32,
}

/// An item that a plugin draws.
struct PluginView {
    id: ItemId,
    rect: Rect,
    /// A running button or scroll bar, so it takes touches.
    interactive: bool,
}

struct ScreenView {
    /// The screen at rest.
    base: Vec<u8>,
    plugins: Vec<PluginView>,
}

/// A finger on the strip.
struct Finger {
    start_x: i32,
    last_x: i32,
    last_seen: u64,
    owner: Owner,
}

/// Who a gesture belongs to. Once it is not `Held`, it never changes.
enum Owner {
    App,
    /// On a plugin's interactive section, and not yet decided.
    Held {
        to: ItemId,
        /// The section's left edge.
        left: i32,
        since: u64,
        samples: Vec<(u64, i32)>,
    },
    Plugin { to: ItemId, left: i32 },
}

/// Horizontal movement between screens. `offset` is how far the showing
/// screen has moved: negative is left, which reveals the next screen from
/// the right; positive reveals the previous one from the left.
enum Nav {
    Idle,
    /// A finger is dragging.
    Dragging { samples: Vec<(u64, i32)> },
    /// Animating from `from` to `to` (0 = stay, -640 = next, 640 = previous).
    Settling { from: f32, to: f32, start: u64, duration: f32 },
}

pub struct App {
    screens: Vec<ScreenView>,
    /// What shows where there is no screen: the general background.
    background: Vec<u8>,
    nav: Nav,
    offset: i32,
    current: usize,
    /// What the device should be showing.
    out: Vec<u8>,
    dirty: bool,
    finger: Option<Finger>,
    /// Touch events not yet taken by the caller.
    touches: Vec<Touches>,
}

impl App {
    /// Render every screen up front, so the application draws nothing while
    /// the display is running.
    pub fn build(cfg: &Config, flags: &[Flag], text: &mut dyn TextRasterizer) -> Result<App, PlatformError> {
        let background = render::background(&cfg.general)?;
        let mut screens = Vec::new();
        for (screen, s) in cfg.screens.iter().enumerate() {
            let base = render::render_screen(s, &background, flags, text)?;
            let mut plugins = Vec::new();
            for (section, (wanted, rect)) in s.sections.iter().zip(render::layout(s)).enumerate() {
                for (item, shown) in wanted.items.iter().enumerate() {
                    if let Kind::Plugin(_) = &shown.kind {
                        let id = ItemId { screen, section, item };
                        let rect = render::item_rect(rect, shown);
                        plugins.push(PluginView { id, rect, interactive: false });
                    }
                }
            }
            screens.push(ScreenView { base, plugins });
        }
        let out = screens[0].base.clone();
        Ok(App { screens, background, nav: Nav::Idle, offset: 0, current: 0, out, dirty: true, finger: None, touches: Vec::new() })
    }

    /// The frame to send if anything changed since the last call.
    pub fn frame_if_changed(&mut self) -> Option<&[u8]> {
        std::mem::take(&mut self.dirty).then_some(self.out.as_slice())
    }

    /// Screen `i` at rest.
    pub fn screen(&self, i: usize) -> &[u8] {
        &self.screens[i].base
    }

    /// A plugin's newest picture (premultiplied BGRA, the size of its item),
    /// and whether it now takes touches.
    pub fn show_plugin(&mut self, id: ItemId, picture: &[u8], interactive: bool) {
        let Some(screen) = self.screens.get_mut(id.screen) else { return };
        let Some(view) = screen.plugins.iter_mut().find(|p| p.id == id) else { return };
        view.interactive = interactive;
        let r = view.rect;
        if picture.len() != r.w * r.h * 4 {
            return;
        }
        for (y, row) in (r.y..).zip(picture.chunks_exact(r.w * 4)) {
            let span = (y * NEXUS_WIDTH + r.x) * 4..(y * NEXUS_WIDTH + r.x + r.w) * 4;
            screen.base[span.clone()].copy_from_slice(&self.background[span.clone()]);
            framebuffer::blend_premultiplied(&mut screen.base[span], row);
        }
        let beside = self.offset != 0 && self.screens.len() > 1 && id.screen == self.neighbor(self.offset);
        if id.screen == self.current || beside {
            self.show_offset(self.offset);
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn take_touches(&mut self) -> Vec<Touches> {
        std::mem::take(&mut self.touches)
    }

    /// True while a settle animation is running, so the caller keeps
    /// ticking at the frame rate.
    pub fn animating(&self) -> bool {
        matches!(self.nav, Nav::Settling { .. })
    }

    fn neighbor(&self, offset: i32) -> usize {
        let n = self.screens.len();
        if offset < 0 { (self.current + 1) % n } else { (self.current + n - 1) % n }
    }

    /// Redraw the output with the showing screen moved by `offset`.
    fn show_offset(&mut self, offset: i32) {
        self.offset = offset;
        if offset == 0 {
            self.out.copy_from_slice(&self.screens[self.current].base);
        } else {
            let other = if self.screens.len() == 1 { &self.background } else { &self.screens[self.neighbor(offset)].base };
            compose(&mut self.out, &self.screens[self.current].base, other, offset);
        }
        self.dirty = true;
    }

    /// Where the content is for a finger that has moved `delta` px.
    fn drag_offset(&self, delta: i32) -> i32 {
        if self.screens.len() > 1 {
            delta.clamp(-(NEXUS_WIDTH as i32), NEXUS_WIDTH as i32)
        } else {
            // Rubber band: easy at first, then harder, capped.
            let pull = BOUNCE_MAX_PX * (1.0 - (-(delta.abs() as f32) / BOUNCE_SOFTNESS_PX).exp());
            (pull.round() as i32) * delta.signum()
        }
    }

    /// Finger speed over the last stretch of the drag, px per ms.
    fn velocity(samples: &[(u64, i32)]) -> f32 {
        let Some(&(t1, x1)) = samples.last() else { return 0.0 };
        let Some(&(t0, x0)) = samples.iter().find(|(t, _)| t1 - t <= VELOCITY_WINDOW_MS) else { return 0.0 };
        if t1 == t0 { 0.0 } else { (x1 - x0) as f32 / (t1 - t0) as f32 }
    }

    /// The finger has left (or gone quiet) mid-drag: pick where to settle.
    fn release_drag(&mut self, now_ms: u64) {
        let Nav::Dragging { samples } = std::mem::replace(&mut self.nav, Nav::Idle) else { return };
        let v = Self::velocity(&samples);
        let off = self.offset;
        let full = NEXUS_WIDTH as f32;
        let to = if self.screens.len() == 1 {
            0.0_f32
        } else if v.abs() >= FLICK_PX_PER_MS && v.signum() == (off as f32).signum() {
            full.copysign(off as f32) // a flick in the direction it is already going
        } else if off.abs() > HALF {
            full.copysign(off as f32)
        } else {
            0.0
        };
        // Negative is a move left, which lands on the next screen.
        let from = off as f32;
        let duration = (SETTLE_MS * (to - from).abs() / full).clamp(MIN_SETTLE_MS, SETTLE_MS);
        self.nav = Nav::Settling { from, to, start: now_ms, duration };
    }

    /// Jump an unfinished settle to its end.
    fn finish_settle(&mut self) {
        if let Nav::Settling { to, .. } = self.nav {
            self.nav = Nav::Idle;
            if to != 0.0 {
                self.current = self.neighbor(if to < 0.0 { -1 } else { 1 });
            }
            self.show_offset(0);
        }
    }

    /// Feed one touch report. `now_ms` is any steadily increasing clock.
    pub fn touch(&mut self, now_ms: u64, t: Touch) {
        self.finish_settle(); // a new touch catches a settling screen at its destination
        let x = t.x as i32;
        let Some(f) = &mut self.finger else {
            if !t.is_lift() {
                let owner = self.plugin_at(now_ms, x).unwrap_or(Owner::App);
                self.finger = Some(Finger { start_x: x, last_x: x, last_seen: now_ms, owner });
            }
            return;
        };
        if !matches!(f.owner, Owner::App) {
            self.plugin_touch(now_ms, t);
            return;
        }
        if t.is_lift() {
            self.finger = None;
            self.release_drag(now_ms);
            return;
        }
        f.last_x = x;
        f.last_seen = now_ms;
        let travel = x - f.start_x;
        if travel.abs() > DRAG_PX && !matches!(self.nav, Nav::Dragging { .. }) {
            self.nav = Nav::Dragging { samples: Vec::new() };
        }
        // Once dragging, the screen follows even back near the start.
        if let Nav::Dragging { samples } = &mut self.nav {
            samples.push((now_ms, x));
            samples.retain(|(t, _)| now_ms - t <= VELOCITY_WINDOW_MS * 2);
            self.show_offset(self.drag_offset(travel));
        }
    }

    /// A new finger at `x` on a plugin's interactive section.
    fn plugin_at(&self, now_ms: u64, x: i32) -> Option<Owner> {
        let view = self.screens[self.current]
            .plugins
            .iter()
            .find(|p| p.interactive && x >= p.rect.x as i32 && x < (p.rect.x + p.rect.w) as i32)?;
        Some(Owner::Held { to: view.id, left: view.rect.x as i32, since: now_ms, samples: vec![(now_ms, x)] })
    }

    /// A report for a finger that is held, or that a plugin owns.
    fn plugin_touch(&mut self, now_ms: u64, t: Touch) {
        let Some(mut f) = self.finger.take() else { return };
        let lifted = t.is_lift();
        let moved = !lifted && t.x as i32 != f.last_x;
        if !lifted {
            f.last_x = t.x as i32;
            f.last_seen = now_ms;
        }
        match &mut f.owner {
            Owner::Held { since, samples, .. } => {
                if !lifted {
                    samples.push((now_ms, f.last_x));
                }
                if lifted || now_ms.saturating_sub(*since) >= HOLD_MS {
                    self.decide(f, now_ms, lifted);
                    return;
                }
            }
            &mut Owner::Plugin { to, left } => {
                let phase = if lifted { Some(Phase::Up) } else { moved.then_some(Phase::Move) };
                if let Some(phase) = phase {
                    let events = vec![PluginTouch { phase, x: f.last_x - left }];
                    self.touches.push(Touches { to, events });
                }
            }
            Owner::App => {}
        }
        if !lifted {
            self.finger = Some(f);
        }
    }

    /// Give a held gesture its owner. A finger that has moved and is at flick
    /// speed is changing screens; anything else is the plugin's, which gets
    /// everything held so far.
    fn decide(&mut self, mut f: Finger, now_ms: u64, lifted: bool) {
        let Owner::Held { to, left, samples, .. } = std::mem::replace(&mut f.owner, Owner::App) else {
            self.finger = Some(f);
            return;
        };
        let travel = f.last_x - f.start_x;
        let speed = Self::velocity(&samples);
        if travel.abs() > DRAG_PX && speed.abs() >= FLICK_PX_PER_MS && speed.signum() == (travel as f32).signum() {
            self.nav = Nav::Dragging { samples };
            self.show_offset(self.drag_offset(travel));
            if lifted {
                self.release_drag(now_ms);
            } else {
                self.finger = Some(f);
            }
            return;
        }
        let mut events = vec![PluginTouch { phase: Phase::Down, x: f.start_x - left }];
        let mut last = f.start_x;
        for &(_, x) in &samples[1..] {
            if x != last {
                events.push(PluginTouch { phase: Phase::Move, x: x - left });
                last = x;
            }
        }
        if lifted {
            events.push(PluginTouch { phase: Phase::Up, x: last - left });
        } else {
            f.owner = Owner::Plugin { to, left };
            self.finger = Some(f);
        }
        self.touches.push(Touches { to, events });
    }

    /// Time passing: advances a settle animation, decides who owns a held
    /// finger, and ends a finger that has gone quiet (a lift we never saw).
    pub fn tick(&mut self, now_ms: u64) {
        if let Nav::Settling { from, to, start, duration } = self.nav {
            let t = (now_ms.saturating_sub(start) as f32 / duration).min(1.0);
            if t >= 1.0 {
                self.finish_settle();
            } else {
                // Ease out; a lone screen overshoots slightly: a bounce.
                let e = if self.screens.len() == 1 { ease_out_back(t) } else { 1.0 - (1.0 - t).powi(3) };
                self.show_offset((from + (to - from) * e).round() as i32);
            }
            return;
        }
        let held_long_enough = self.finger.as_ref().is_some_and(|f| {
            matches!(f.owner, Owner::Held { since, .. } if now_ms.saturating_sub(since) >= HOLD_MS)
        });
        if held_long_enough && let Some(f) = self.finger.take() {
            self.decide(f, now_ms, false);
        }
        if let Some(f) = self.finger.take_if(|f| now_ms.saturating_sub(f.last_seen) > STALE_MS) {
            if let Owner::Plugin { to, left } = f.owner {
                let events = vec![PluginTouch { phase: Phase::Lost, x: f.last_x - left }];
                self.touches.push(Touches { to, events });
            }
            self.release_drag(now_ms);
        }
    }
}

/// Slightly overshoots 1, then settles.
fn ease_out_back(t: f32) -> f32 {
    const C1: f32 = 1.2;
    let u = t - 1.0;
    1.0 + (C1 + 1.0) * u.powi(3) + C1 * u.powi(2)
}

/// `cur` moved horizontally by `offset` pixels, with `other` filling the
/// space that opens up: its left edge when `offset` is negative (cur moved
/// left), its right edge when positive.
fn compose(out: &mut [u8], cur: &[u8], other: &[u8], offset: i32) {
    const STRIDE: usize = NEXUS_WIDTH * 4;
    let d = (offset.unsigned_abs() as usize).min(NEXUS_WIDTH);
    for y in 0..NEXUS_HEIGHT {
        let row = y * STRIDE;
        if offset < 0 {
            out[row..row + STRIDE - d * 4].copy_from_slice(&cur[row + d * 4..row + STRIDE]);
            out[row + STRIDE - d * 4..row + STRIDE].copy_from_slice(&other[row..row + d * 4]);
        } else {
            out[row + d * 4..row + STRIDE].copy_from_slice(&cur[row..row + STRIDE - d * 4]);
            out[row..row + d * 4].copy_from_slice(&other[row + STRIDE - d * 4..row + STRIDE]);
        }
    }
}

#[allow(dead_code)]
const _: () = assert!(NEXUS_FRAME_BYTES == NEXUS_WIDTH * NEXUS_HEIGHT * 4);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::PlatformError;
    use crate::text::{TextLayer, TextStyle};
    use std::path::Path;

    struct NoText;
    impl TextRasterizer for NoText {
        fn draw(&mut self, _: &str, _: &TextStyle) -> Result<TextLayer, PlatformError> {
            Ok(TextLayer::transparent())
        }
    }

    /// One screen of three outlined boxes, 100 px each.
    fn app() -> App {
        let c = Config::parse(
            "screens:\n  a:\n    sections:\n\
             \x20     - {name: A, width: 100, plugin: p}\n\
             \x20     - {name: B, width: 100, plugin: p}\n\
             \x20     - {name: C, width: 100, plugin: p}\n",
            Path::new("."),
        )
        .unwrap();
        let mut a = App::build(&c, &[], &mut NoText).unwrap();
        assert!(a.frame_if_changed().is_some()); // the first frame
        a
    }

    fn down(x: u16) -> Touch {
        Touch { down: true, x, flags: 0 }
    }
    const LIFT: Touch = Touch { down: false, x: 0, flags: 0 };

    fn out(a: &App) -> Vec<u8> {
        a.out.clone()
    }

    /// Run a finger through `xs` (every 10 ms), then lift.
    fn gesture(a: &mut App, xs: &[u16]) {
        for (i, &x) in xs.iter().enumerate() {
            a.touch(i as u64 * 10, down(x));
        }
        a.touch(xs.len() as u64 * 10, LIFT);
    }

    #[test]
    fn first_frame_then_nothing_until_something_changes() {
        let mut a = app();
        assert!(a.frame_if_changed().is_none());
        a.tick(1000);
        assert!(a.frame_if_changed().is_none());
    }

    #[test]
    fn a_tap_on_what_the_application_draws_does_nothing() {
        let mut a = app();
        gesture(&mut a, &[150, 150, 150]);
        gesture(&mut a, &[500, 500]);
        assert!(a.take_touches().is_empty());
        assert!(a.frame_if_changed().is_none());
    }

    #[test]
    fn stray_lift_is_ignored() {
        let mut a = app();
        a.touch(0, LIFT);
        assert!(a.take_touches().is_empty());
        assert!(a.frame_if_changed().is_none());
    }

    #[test]
    fn a_tracking_dropout_is_not_a_lift() {
        let dropout = |x| Touch { down: false, x, flags: 4 };
        let mut a = plugin_app();
        a.touch(0, down(50));
        a.touch(10, dropout(50));
        a.touch(20, down(50));
        a.touch(30, LIFT);
        assert_eq!(sent(&mut a), [(Down, 50), (Up, 50)]);
        let mut a = app();
        a.touch(0, down(500));
        a.touch(10, down(450));
        a.touch(20, dropout(440));
        a.touch(30, down(430));
        assert!(!a.animating());
        assert!(a.offset < 0, "still dragging");
    }

    // ---- navigation -------------------------------------------------------

    /// Three screens that look different from each other.
    fn nav_app() -> App {
        let c = Config::parse(
            "screens:\n\
             \x20 a:\n    sections: [{name: x, width: 640, plugin: p}]\n\
             \x20 b:\n    sections: [{name: x, width: 300, plugin: p}]\n\
             \x20 c:\n    sections: [{name: x, width: 100, plugin: p}]\n",
            Path::new("."),
        )
        .unwrap();
        let mut a = App::build(&c, &[], &mut NoText).unwrap();
        assert!(a.frame_if_changed().is_some());
        a
    }

    fn base(a: &App, i: usize) -> Vec<u8> {
        a.screens[i].base.clone()
    }

    /// Let any settle animation run to its end.
    fn settle(a: &mut App, from_ms: u64) -> u64 {
        let mut t = from_ms;
        while a.animating() {
            t += 15;
            a.tick(t);
            assert!(t < from_ms + 1000, "settle never ended");
        }
        t
    }

    /// Drag from x0 to x1 over `ms`, in 10 ms steps, and lift.
    fn drag(a: &mut App, x0: i32, x1: i32, ms: u64) -> u64 {
        let steps = (ms / 10).max(1);
        for i in 0..=steps {
            let x = x0 + ((x1 - x0) as i64 * i as i64 / steps as i64) as i32;
            a.touch(i * 10, down(x as u16));
        }
        a.touch(steps * 10 + 10, LIFT);
        steps * 10 + 10
    }

    #[test]
    fn dragging_moves_the_content_with_the_finger() {
        let mut a = nav_app();
        let (s0, s1) = (base(&a, 0), base(&a, 1));
        assert_ne!(s0, s1);
        a.touch(0, down(400));
        a.touch(10, down(300)); // 100 px left
        let px = |buf: &[u8], x: usize, y: usize| buf[(y * 640 + x) * 4..][..4].to_vec();
        for y in [0, 10, 47] {
            for x in [0, 100, 539] {
                assert_eq!(px(&a.out, x, y), px(&s0, x + 100, y), "current screen shifted left at ({x},{y})");
            }
            for x in [540, 600, 639] {
                assert_eq!(px(&a.out, x, y), px(&s1, x - 540, y), "next screen entering at ({x},{y})");
            }
        }
        a.touch(20, down(550)); // 150 px right of where it landed: previous screen (wraps to c) enters left
        let s2 = base(&a, 2);
        assert_eq!(px(&a.out, 0, 20), px(&s2, 640 - 150, 20));
        assert_eq!(px(&a.out, 150, 20), px(&s0, 0, 20));
    }

    #[test]
    fn slow_drag_past_half_settles_on_the_next_screen() {
        let mut a = nav_app();
        let t = drag(&mut a, 600, 200, 2000); // 400 px, slowly: 0.2 px/ms
        assert!(a.animating());
        settle(&mut a, t);
        assert_eq!(a.current, 1);
        assert_eq!(a.out, base(&a, 1));
    }

    #[test]
    fn slow_drag_short_of_half_returns() {
        let mut a = nav_app();
        let t = drag(&mut a, 400, 200, 2000); // 200 px, slowly
        settle(&mut a, t);
        assert_eq!(a.current, 0);
        assert_eq!(a.out, base(&a, 0));
    }

    #[test]
    fn quick_flick_jumps_even_when_short() {
        let mut a = nav_app();
        let t = drag(&mut a, 400, 330, 70); // 70 px in 70 ms: 1 px/ms
        settle(&mut a, t);
        assert_eq!(a.current, 1);
    }

    #[test]
    fn flick_back_against_the_drag_does_not_jump() {
        let mut a = nav_app();
        // Drag left 60 px slowly, then flick right quickly and lift while still right of start...
        for (i, x) in [400u16, 380, 360, 340].iter().enumerate() {
            a.touch(i as u64 * 100, down(*x));
        }
        for (i, x) in [345u16, 360, 380].iter().enumerate() {
            a.touch(300 + (i as u64 + 1) * 10, down(*x));
        }
        a.touch(340, LIFT);
        let t = settle(&mut a, 340);
        let _ = t;
        assert_eq!(a.current, 0, "moving back toward where it started is not a flick forward");
    }

    #[test]
    fn dragging_right_wraps_to_the_last_screen() {
        let mut a = nav_app();
        let t = drag(&mut a, 100, 560, 2000);
        settle(&mut a, t);
        assert_eq!(a.current, 2);
        assert_eq!(a.out, base(&a, 2));
        // And forward from the last wraps to the first.
        let t = drag(&mut a, 560, 100, 2000);
        settle(&mut a, t + 5000);
        assert_eq!(a.current, 0);
    }

    #[test]
    fn a_touch_catches_a_settling_screen() {
        let mut a = nav_app();
        let t = drag(&mut a, 600, 100, 400); // flick to b
        assert!(a.animating());
        // Touch again before the animation is over: it lands on b.
        a.touch(t + 5, down(300));
        assert!(!a.animating());
        assert_eq!(a.current, 1);
        a.touch(t + 15, LIFT);
        assert_eq!(a.out, base(&a, 1));
    }

    #[test]
    fn animating_frames_change_every_tick_and_idle_screens_do_not() {
        let mut a = nav_app();
        let t = drag(&mut a, 600, 100, 400);
        let mut frames = 0;
        let mut now = t;
        while a.animating() {
            now += 30;
            a.tick(now);
            if a.frame_if_changed().is_some() {
                frames += 1;
            }
        }
        assert!(frames >= 2, "{frames}");
        assert!(a.frame_if_changed().is_none());
        a.tick(now + 1000);
        assert!(a.frame_if_changed().is_none());
    }

    #[test]
    fn a_lost_lift_mid_drag_still_settles() {
        let mut a = nav_app();
        for i in 0..20u64 {
            a.touch(i * 10, down((600 - i as u16 * 10).max(100)));
        }
        a.tick(200 + STALE_MS + 1);
        assert!(a.animating());
        settle(&mut a, 200 + STALE_MS + 1);
        assert_eq!(a.current, 1);
    }

    #[test]
    fn single_screen_bounces_and_stays() {
        let mut a = app(); // one screen
        let rest = out(&a);
        a.touch(0, down(300));
        a.touch(10, down(100)); // pulls 200 px left
        assert_ne!(out(&a), rest);
        assert!(a.offset < 0 && a.offset >= -(BOUNCE_MAX_PX as i32), "offset {}", a.offset);
        a.touch(20, LIFT);
        assert!(a.animating());
        let mut t = 20;
        let mut min = a.offset;
        let mut max = a.offset;
        while a.animating() {
            t += 10;
            a.tick(t);
            min = min.min(a.offset);
            max = max.max(a.offset);
        }
        assert!(max <= 4, "overshoot is slight: {max}");
        assert_eq!(a.offset, 0);
        assert_eq!(out(&a), rest);
        assert_eq!(a.current, 0);
    }

    // ---- plugins ----------------------------------------------------------

    /// Two screens. On the first: a running button at 0..100, a visual at
    /// 100..200, and a plugin that has not started at 200..300.
    fn plugin_app() -> App {
        let c = Config::parse(
            "screens:\n\
             \x20 a:\n    sections:\n\
             \x20     - {name: b, width: 100, plugin: p}\n\
             \x20     - {name: v, width: 100, plugin: p}\n\
             \x20     - {name: s, width: 100, plugin: p}\n\
             \x20 z:\n    sections: [{name: x, width: 640, plugin: p}]\n",
            Path::new("."),
        )
        .unwrap();
        let mut a = App::build(&c, &[], &mut NoText).unwrap();
        a.show_plugin(section(0), &solid(100, [9, 9, 9, 255]), true);
        a.show_plugin(section(1), &solid(100, [5, 5, 5, 255]), false);
        a.frame_if_changed();
        a
    }

    fn section(i: usize) -> ItemId {
        ItemId { screen: 0, section: i, item: 0 }
    }

    fn solid(width: usize, pixel: [u8; 4]) -> Vec<u8> {
        pixel.repeat(width * 48)
    }

    /// The touch events sent to the plugin at section 0 since the last call.
    fn sent(a: &mut App) -> Vec<(Phase, i32)> {
        a.take_touches()
            .into_iter()
            .flat_map(|t| {
                assert_eq!(t.to, section(0));
                t.events
            })
            .map(|t| (t.phase, t.x))
            .collect()
    }

    use Phase::{Down, Lost, Move, Up};

    #[test]
    fn stacked_pictures_land_on_their_own_rows() {
        let c = Config::parse(
            "screens:\n  a:\n    sections:\n\
             \x20     - {name: gap, width: 100, plugin: p}\n\
             \x20     - {name: s, width: 100, spacing: just, stack: [{plugin: p, height: 10}, {plugin: p, height: 20}]}\n",
            Path::new("."),
        )
        .unwrap();
        let mut a = App::build(&c, &[], &mut NoText).unwrap();
        let id = |item| ItemId { screen: 0, section: 1, item };
        a.show_plugin(id(0), &[7, 7, 7, 255].repeat(100 * 10), false);
        a.show_plugin(id(1), &[8, 8, 8, 255].repeat(100 * 20), false);
        // A picture of the wrong size is ignored.
        a.show_plugin(id(1), &solid(100, [1, 1, 1, 255]), false);
        let column: Vec<u8> = (0..48).map(|y| a.screen(0)[(y * 640 + 150) * 4]).collect();
        assert_eq!(column, [vec![7; 10], vec![0; 18], vec![8; 20]].concat());
        assert_eq!(a.screen(0)[(5 * 640 + 99) * 4], 0, "its neighbour is untouched");
        a.touch(0, down(150));
        a.touch(10, LIFT);
        assert!(a.take_touches().is_empty());
    }

    #[test]
    fn a_quick_tap_reaches_the_plugin_on_lift() {
        let mut a = plugin_app();
        let rest = out(&a);
        a.touch(0, down(50));
        a.touch(10, down(50));
        a.tick(90);
        assert!(sent(&mut a).is_empty(), "held");
        a.touch(95, LIFT);
        assert_eq!(sent(&mut a), [(Down, 50), (Up, 50)]);
        assert_eq!(out(&a), rest);
        assert!(!a.animating());
    }

    #[test]
    fn after_the_hold_the_plugin_gets_the_held_events_then_live_ones() {
        let mut a = plugin_app();
        a.touch(0, down(50));
        a.touch(40, down(53));
        a.touch(70, down(53));
        a.touch(99, down(55));
        assert!(sent(&mut a).is_empty());
        a.touch(100, down(56));
        assert_eq!(sent(&mut a), [(Down, 50), (Move, 53), (Move, 55), (Move, 56)]);
        a.touch(110, down(56));
        assert!(sent(&mut a).is_empty(), "no move without movement");
        a.touch(120, down(60));
        a.touch(130, LIFT);
        assert_eq!(sent(&mut a), [(Move, 60), (Up, 60)]);
    }

    #[test]
    fn the_hold_ends_on_time_without_further_reports() {
        let mut a = plugin_app();
        a.touch(0, down(50));
        a.tick(HOLD_MS - 1);
        assert!(sent(&mut a).is_empty());
        a.tick(HOLD_MS);
        assert_eq!(sent(&mut a), [(Down, 50)]);
        a.tick(STALE_MS + 1);
        assert_eq!(sent(&mut a), [(Lost, 50)]);
        a.touch(1000, LIFT); // a late lift is a stray
        assert!(sent(&mut a).is_empty());
    }

    #[test]
    fn a_lost_touch_reports_the_last_position() {
        let mut a = plugin_app();
        a.touch(0, down(50));
        a.touch(100, down(52));
        a.touch(110, down(58));
        a.tick(111 + STALE_MS);
        assert_eq!(sent(&mut a), [(Down, 50), (Move, 52), (Move, 58), (Lost, 58)]);
        // Even when the hold and the silence are noticed together.
        a.touch(1000, down(20));
        a.tick(2000);
        assert_eq!(sent(&mut a), [(Down, 20), (Lost, 20)]);
    }

    #[test]
    fn a_flick_on_a_plugin_changes_screen_and_the_plugin_hears_nothing() {
        // Lifting within the hold, and still down when it ends.
        for lift_at in [60, 160] {
            let mut a = plugin_app();
            let steps = (lift_at / 10).min(12);
            for i in 0..steps {
                a.touch(i * 10, down(90 - i as u16 * 7));
            }
            a.touch(lift_at, LIFT);
            assert!(sent(&mut a).is_empty(), "lift at {lift_at}");
            settle(&mut a, lift_at);
            assert_eq!(a.current, 1, "lift at {lift_at}");
        }
    }

    #[test]
    fn once_a_flick_is_decided_the_screen_follows_the_finger() {
        let mut a = plugin_app();
        for i in 0..=10u64 {
            a.touch(i * 10, down(90 - i as u16 * 6));
        }
        assert_eq!(a.offset, -60);
        a.touch(110, down(10));
        assert_eq!(a.offset, -80);
    }

    #[test]
    fn slow_drags_and_short_fast_moves_belong_to_the_plugin() {
        let mut a = plugin_app();
        // 30 px at 0.3 px/ms.
        for i in 0..=10u64 {
            a.touch(i * 10, down(40 + i as u16 * 3));
        }
        let got = sent(&mut a);
        assert_eq!((got[0], *got.last().unwrap()), ((Down, 40), (Move, 70)));
        // It keeps the gesture however fast it gets, and off the section.
        a.touch(110, down(300));
        a.touch(120, down(5));
        a.touch(130, LIFT);
        assert_eq!(sent(&mut a), [(Move, 300), (Move, 5), (Up, 5)]);
        assert_eq!((a.offset, a.current), (0, 0));
        // 16 px is not a drag, however fast.
        a.touch(1000, down(40));
        a.touch(1010, down(56));
        a.touch(1020, LIFT);
        assert_eq!(sent(&mut a), [(Down, 40), (Move, 56), (Up, 56)]);
    }

    #[test]
    fn fast_movement_back_toward_the_start_is_not_a_flick() {
        let mut a = plugin_app();
        for (t, x) in [(0, 20u16), (10, 90), (40, 90), (80, 90), (85, 60)] {
            a.touch(t, down(x));
        }
        // Lifts 40 px right of the start, moving left at over 0.4 px/ms.
        a.touch(86, down(40));
        a.touch(90, LIFT);
        let got = sent(&mut a);
        assert_eq!(got.last(), Some(&(Up, 40)), "{got:?}");
        assert_eq!((a.offset, a.current), (0, 0));
    }

    #[test]
    fn positions_are_relative_to_the_section() {
        let mut a = plugin_app();
        a.show_plugin(section(1), &solid(100, [5, 5, 5, 255]), true);
        a.touch(0, down(150));
        a.tick(HOLD_MS);
        a.touch(110, down(90));
        let touches = a.take_touches();
        let last = touches.last().expect("a move");
        assert_eq!((last.to, last.events[0].x), (section(1), -10));
    }

    #[test]
    fn sections_that_take_no_touch_leave_the_gesture_to_the_app() {
        // The visual, then the plugin that has not drawn yet: drags move the
        // screen at once.
        for x in [190u16, 290] {
            let mut a = plugin_app();
            a.touch(0, down(x));
            a.touch(100, down(x - 30));
            assert_eq!(a.offset, -30, "from {x}");
            assert!(a.take_touches().is_empty());
        }
        // A plugin that fails stops taking touches.
        let mut a = plugin_app();
        a.show_plugin(section(0), &solid(100, [0, 0, 64, 255]), false);
        a.touch(0, down(50));
        a.touch(10, LIFT);
        assert!(a.take_touches().is_empty());
    }

    #[test]
    fn plugin_pictures_are_blended_over_the_background() {
        let mut a = plugin_app();
        let px = |buf: &[u8], x: usize| buf[(20 * 640 + x) * 4..][..4].to_vec();
        assert_eq!(px(a.screen(0), 50), [9, 9, 9, 255]);
        let before = out(&a);
        // Half-transparent white over the black background.
        a.show_plugin(section(0), &solid(100, [128, 128, 128, 128]), true);
        assert!(a.frame_if_changed().is_some());
        assert_eq!(px(&a.out, 50), [128, 128, 128, 255]);
        assert_eq!(px(&a.out, 100), px(&before, 100), "only its own section");
        // A transparent picture shows the background, not the previous one.
        a.show_plugin(section(0), &solid(100, [0; 4]), true);
        assert_eq!(px(&a.out, 50), [0, 0, 0, 255]);
        // Wrong sizes and unknown sections are ignored.
        a.frame_if_changed();
        a.show_plugin(section(0), &solid(99, [1; 4]), true);
        a.show_plugin(section(3), &solid(100, [1; 4]), true);
        assert!(a.frame_if_changed().is_none());
    }

    #[test]
    fn new_pictures_show_while_screens_move() {
        let mut a = plugin_app();
        a.touch(0, down(500));
        a.touch(100, down(480)); // 20 px left, on empty space
        a.show_plugin(section(0), &solid(100, [7, 7, 7, 255]), true);
        assert_eq!(a.out[..4], [7, 7, 7, 255]);
        assert_eq!(a.offset, -20);
        // On the screen sliding into view.
        let mut a = plugin_app();
        a.touch(0, down(100));
        a.touch(100, down(500)); // past half way
        a.touch(110, LIFT);
        settle(&mut a, 110);
        assert_eq!(a.current, 1);
        a.touch(2000, down(500));
        a.touch(2100, down(400)); // screen 0 enters from the right
        a.show_plugin(section(0), &solid(100, [6, 6, 6, 255]), true);
        assert_eq!(a.out[540 * 4..541 * 4], [6, 6, 6, 255]);
    }

    #[test]
    fn compose_edges() {
        let cur = [1u8; NEXUS_FRAME_BYTES];
        let other = [2u8; NEXUS_FRAME_BYTES];
        let mut o = vec![0u8; NEXUS_FRAME_BYTES];
        compose(&mut o, &cur, &other, -10);
        assert_eq!((o[0], o[629 * 4], o[630 * 4], o[639 * 4]), (1, 1, 2, 2));
        compose(&mut o, &cur, &other, 10);
        assert_eq!((o[0], o[9 * 4], o[10 * 4], o[639 * 4]), (2, 2, 1, 1));
        compose(&mut o, &cur, &other, -640);
        assert!(o.iter().all(|&b| b == 2));
        compose(&mut o, &cur, &other, 640);
        assert!(o.iter().all(|&b| b == 2));
    }
}
