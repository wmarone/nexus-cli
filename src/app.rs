//! The running display: which screen is showing, what the finger is doing,
//! and the one buffer that gets sent to the device.
//!
//! This is a pure state machine. The caller feeds it touch reports and the
//! time, and asks for a frame when something changed, so it runs the same
//! with or without hardware.
//!
//! Memory: one 640x48 buffer per screen (the screen at rest), one for the
//! frame being sent, plus a small pressed-button image per button.

use nexus_rs::screen::{NEXUS_FRAME_BYTES, NEXUS_HEIGHT, NEXUS_WIDTH};
use nexus_rs::touch::{GestureKind, GestureTracker, Touch};

use crate::config::{Action, Config, Kind};
use crate::error::PlatformError;
use crate::framebuffer::Rect;
use crate::render;
use crate::text::TextRasterizer;

/// A finger that moves further than this from where it landed is dragging,
/// not pressing. Matches the library's tap/drag threshold.
const DRAG_PX: i32 = 16;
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

/// Something the app wants done outside itself.
#[derive(Debug, PartialEq, Eq)]
pub enum Effect {
    /// Launch a program (`run` action).
    Run(String),
    /// A button was tapped whose action is not implemented yet.
    Placeholder(String),
}

struct ButtonView {
    name: String,
    rect: Rect,
    action: Action,
    /// The button held down: `rect.w` x 48 BGRA.
    pressed: Vec<u8>,
}

struct ScreenView {
    /// The screen at rest.
    base: Vec<u8>,
    buttons: Vec<ButtonView>,
}

/// A finger on the strip.
struct Finger {
    start_x: i32,
    last_x: i32,
    last_seen: u64,
    /// Button under the finger when it landed.
    button: Option<usize>,
    /// Moved too far to be a press.
    dragged: bool,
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
    tracker: GestureTracker,
    effects: Vec<Effect>,
}

impl App {
    /// Render every screen and every button's pressed look up front, so
    /// nothing is drawn while the display is running.
    pub fn build(cfg: &Config, text: &mut dyn TextRasterizer) -> Result<App, PlatformError> {
        let background = render::background(&cfg.general)?;
        let mut screens = Vec::new();
        for s in &cfg.screens {
            let base = render::render_screen(s, &background, text)?;
            let mut buttons = Vec::new();
            for (section, rect) in s.sections.iter().zip(render::layout(s)) {
                if let Kind::Button(b) = &section.kind {
                    let pressed = render::render_region(section, rect, &background, text, true)
                        .map_err(|e| PlatformError::Other(format!("screen '{}', section '{}': {e}", s.name, section.name)))?;
                    buttons.push(ButtonView { name: section.name.clone(), rect, action: b.action.clone(), pressed });
                }
            }
            screens.push(ScreenView { base, buttons });
        }
        let out = screens[0].base.clone();
        Ok(App { screens, background, nav: Nav::Idle, offset: 0, current: 0, out, dirty: true, finger: None, tracker: GestureTracker::default(), effects: Vec::new() })
    }

    /// The frame to send if anything changed since the last call.
    pub fn frame_if_changed(&mut self) -> Option<&[u8]> {
        std::mem::take(&mut self.dirty).then_some(self.out.as_slice())
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    fn button_at(&self, x: i32) -> Option<usize> {
        self.screens[self.current]
            .buttons
            .iter()
            .position(|b| x >= b.rect.x as i32 && x < (b.rect.x + b.rect.w) as i32)
    }

    /// Show button `i` held down or at rest.
    fn show_button(&mut self, i: usize, pressed: bool) {
        let screen = &self.screens[self.current];
        let b = &screen.buttons[i];
        let (src, src_w) = if pressed { (&b.pressed, b.rect.w) } else { (&screen.base, NEXUS_WIDTH) };
        let src_x = if pressed { 0 } else { b.rect.x };
        for y in 0..NEXUS_HEIGHT {
            let from = (y * src_w + src_x) * 4;
            let to = (y * NEXUS_WIDTH + b.rect.x) * 4;
            self.out[to..to + b.rect.w * 4].copy_from_slice(&src[from..from + b.rect.w * 4]);
        }
        self.dirty = true;
    }

    /// Is the finger (still) on the button it landed on, and not dragging?
    fn holding(&self, f: &Finger) -> Option<usize> {
        let i = f.button?;
        let r = self.screens[self.current].buttons[i].rect;
        (!f.dragged && f.last_x >= r.x as i32 && f.last_x < (r.x + r.w) as i32).then_some(i)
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
        let gesture = self.tracker.feed(now_ms, t);
        if t.is_lift() {
            let finger = self.finger.take();
            if matches!(self.nav, Nav::Dragging { .. }) {
                self.release_drag(now_ms);
                return;
            }
            if let (Some(f), Some(g)) = (finger, gesture) {
                if let (Some(i), GestureKind::Tap) = (f.button, g.kind) {
                    if self.holding(&f) == Some(i) {
                        self.show_button(i, false);
                        self.fire(i);
                    }
                }
                // Released off the button: it was already shown at rest.
            }
            return;
        }

        let x = t.x as i32;
        let before = self.finger.as_ref().and_then(|f| self.holding(f));
        let landing = self.finger.is_none();
        if landing {
            self.finger = Some(Finger { start_x: x, last_x: x, last_seen: now_ms, button: self.button_at(x), dragged: false });
        }
        let f = self.finger.as_mut().expect("finger set above");
        f.last_x = x;
        f.last_seen = now_ms;
        if (x - f.start_x).abs() > DRAG_PX {
            f.dragged = true;
        }
        let (start_x, dragged) = (f.start_x, f.dragged);
        let after = self.finger.as_ref().and_then(|f| self.holding(f));
        if before != after {
            if let Some(i) = before {
                self.show_button(i, false);
            }
            if let Some(i) = after {
                self.show_button(i, true);
            }
        }
        if landing {
            if let Some(i) = after {
                self.show_button(i, true);
            }
        }

        if dragged {
            if !matches!(self.nav, Nav::Dragging { .. }) {
                self.nav = Nav::Dragging { samples: Vec::new() };
            }
            if let Nav::Dragging { samples } = &mut self.nav {
                samples.push((now_ms, x));
                samples.retain(|(t, _)| now_ms - t <= VELOCITY_WINDOW_MS * 2);
            }
            let off = self.drag_offset(x - start_x);
            self.show_offset(off);
        }
    }

    /// Time passing: advances a settle animation, and cancels a finger that
    /// has gone quiet (a lift we never saw).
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
        let stale = self.finger.as_ref().is_some_and(|f| now_ms.saturating_sub(f.last_seen) > STALE_MS);
        if stale {
            if let Some(i) = self.finger.as_ref().and_then(|f| self.holding(f)) {
                self.show_button(i, false);
            }
            self.finger = None;
            self.tracker = GestureTracker::default();
            self.release_drag(now_ms);
        }
    }

    fn fire(&mut self, button: usize) {
        let b = &self.screens[self.current].buttons[button];
        self.effects.push(match &b.action {
            Action::Run { target } => Effect::Run(target.clone()),
            Action::Play { .. } => Effect::Placeholder(format!("button '{}': action 'play' is not implemented yet", b.name)),
            Action::Custom { .. } => Effect::Placeholder(format!("button '{}': action 'custom' is not implemented yet", b.name)),
        });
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

    /// Button A at x 0..100, a label at 100..200, button B at 200..300.
    fn app() -> App {
        let c = Config::parse(
            "screens:\n  a:\n    sections:\n\
             \x20     - {name: A, width: 100, type: button, style: win95, action: run, target: 'echo a'}\n\
             \x20     - {name: L, width: 100, type: textlabel, text: x}\n\
             \x20     - {name: B, width: 100, type: button, style: win95, action: custom}\n",
            Path::new("."),
        )
        .unwrap();
        let mut a = App::build(&c, &mut NoText).unwrap();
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
    fn tap_fires_on_release_not_on_press() {
        let mut a = app();
        a.touch(0, down(50));
        assert!(a.take_effects().is_empty());
        a.touch(10, down(50));
        a.touch(20, LIFT);
        assert_eq!(a.take_effects(), [Effect::Run("echo a".into())]);
        assert!(a.take_effects().is_empty());
    }

    #[test]
    fn pressed_button_looks_different_only_inside_its_rect() {
        let mut a = app();
        let rest = out(&a);
        a.touch(0, down(50));
        assert!(a.frame_if_changed().is_some());
        let held = out(&a);
        assert_ne!(held, rest);
        for y in 0..48 {
            for x in 0..640 {
                let i = (y * 640 + x) * 4;
                if x >= 100 {
                    assert_eq!(held[i..i + 4], rest[i..i + 4], "({x},{y}) outside the button changed");
                }
            }
        }
        a.touch(10, LIFT);
        assert_eq!(out(&a), rest, "release restores the resting look");
    }

    #[test]
    fn tap_on_a_label_or_empty_space_does_nothing() {
        let mut a = app();
        gesture(&mut a, &[150, 150, 150]);
        gesture(&mut a, &[500, 500]);
        assert!(a.take_effects().is_empty());
        assert!(a.frame_if_changed().is_none());
    }

    #[test]
    fn sliding_off_cancels_and_sliding_back_re_arms() {
        let mut a = app();
        let rest = out(&a);
        a.touch(0, down(90));
        a.touch(10, down(105)); // off the button, but within the drag distance
        assert_eq!(out(&a), rest, "no longer shown pressed");
        a.touch(20, LIFT);
        assert!(a.take_effects().is_empty(), "released off the button");

        a.touch(100, down(90));
        a.touch(110, down(103));
        a.touch(120, down(95)); // back on
        assert_ne!(out(&a), rest);
        a.touch(130, LIFT);
        assert_eq!(a.take_effects(), [Effect::Run("echo a".into())]);
    }

    #[test]
    fn dragging_never_presses_or_fires() {
        let mut a = app();
        let rest = out(&a);
        gesture(&mut a, &[10, 40, 70, 90, 60, 30, 50]); // wanders, travels > 16 px, ends on the button
        assert!(a.take_effects().is_empty());
        settle(&mut a, 100); // this is a one-screen config: the bounce plays out
        assert_eq!(out(&a), rest);
    }

    #[test]
    fn tracking_dropout_keeps_the_press() {
        let mut a = app();
        a.touch(0, down(50));
        a.touch(10, Touch { down: false, x: 50, flags: 4 }); // dropout, not a lift
        a.touch(20, down(50));
        a.touch(30, LIFT);
        assert_eq!(a.take_effects().len(), 1);
    }

    #[test]
    fn a_missed_lift_cancels_the_press() {
        let mut a = app();
        let rest = out(&a);
        a.touch(0, down(50));
        assert_ne!(out(&a), rest);
        a.tick(STALE_MS - 1);
        assert_ne!(out(&a), rest, "still held");
        a.tick(STALE_MS + 1);
        assert_eq!(out(&a), rest);
        a.touch(1000, LIFT); // the late lift is a stray
        assert!(a.take_effects().is_empty());
        // And a fresh tap works afterwards.
        gesture(&mut a, &[250, 250]);
        assert_eq!(a.take_effects(), [Effect::Placeholder("button 'B': action 'custom' is not implemented yet".into())]);
    }

    #[test]
    fn stray_lift_is_ignored() {
        let mut a = app();
        a.touch(0, LIFT);
        assert!(a.take_effects().is_empty());
        assert!(a.frame_if_changed().is_none());
    }

    // ---- navigation -------------------------------------------------------

    /// Three screens that look different from each other.
    fn nav_app() -> App {
        let c = Config::parse(
            "screens:\n\
             \x20 a:\n    sections: [{name: x, width: 640, type: graph}]\n\
             \x20 b:\n    sections: [{name: x, width: 640, type: data, visual: histogram}]\n\
             \x20 c:\n    sections: [{name: x, width: 640, type: button, style: win95, action: custom}]\n",
            Path::new("."),
        )
        .unwrap();
        let mut a = App::build(&c, &mut NoText).unwrap();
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
        assert!(a.take_effects().is_empty());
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
    fn dragging_from_a_button_never_taps_it() {
        let mut a = nav_app();
        // Screen c is one big button; get there, then drag across it.
        let t = drag(&mut a, 100, 560, 2000);
        settle(&mut a, t);
        assert_eq!(a.current, 2);
        let t2 = drag(&mut a, 500, 100, 2000);
        settle(&mut a, t2 + 5000);
        assert!(a.take_effects().is_empty());
    }

    #[test]
    fn taps_still_work_after_a_settle_and_a_touch_catches_a_settling_screen() {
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
