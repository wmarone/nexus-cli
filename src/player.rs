//! Plays an `Animation` by sending frames at the pace the file specifies.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::media::Animation;

/// Longest single sleep, so a stop request is noticed promptly.
const SLICE: Duration = Duration::from_millis(50);
/// If we fall this far behind, resynchronise instead of racing to catch up.
const MAX_LAG: Duration = Duration::from_secs(1);

/// Sleep until `deadline`, returning early (true) if `stop` is set.
fn sleep_until(deadline: Instant, stop: &AtomicBool) -> bool {
    loop {
        if stop.load(Ordering::Relaxed) {
            return true;
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        std::thread::sleep((deadline - now).min(SLICE));
    }
}

/// Show `anim`. A still image is sent once and returns. An animation loops
/// until `stop` is set; the frame in flight is always completed first, so the
/// display is never left with a half-uploaded image.
///
/// If sending a frame takes longer than its delay, frames whose time has
/// already passed are skipped so the animation keeps its real-time speed.
pub fn play<E>(
    anim: &Animation,
    stop: &AtomicBool,
    mut send: impl FnMut(&[u8]) -> Result<(), E>,
) -> Result<(), E> {
    if !anim.is_animated() {
        return send(&anim.frames[0].bgra);
    }
    let mut start = Instant::now(); // scheduled start of the current frame
    loop {
        for frame in &anim.frames {
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            let end = start + frame.delay;
            if Instant::now() < end {
                send(&frame.bgra)?;
                if sleep_until(end, stop) {
                    return Ok(());
                }
            }
            start = end;
            let now = Instant::now();
            if now.saturating_duration_since(start) > MAX_LAG {
                start = now;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::Frame;
    use std::cell::RefCell;

    fn anim(delays_ms: &[u64]) -> Animation {
        Animation {
            frames: delays_ms
                .iter()
                .enumerate()
                .map(|(i, &ms)| Frame { bgra: vec![i as u8; 4], delay: Duration::from_millis(ms) })
                .collect(),
            native: None,
        }
    }

    #[test]
    fn still_is_sent_once() {
        let a = Animation::still(vec![7; 4]);
        let sent = RefCell::new(vec![]);
        play(&a, &AtomicBool::new(false), |f| -> Result<(), ()> {
            sent.borrow_mut().push(f[0]);
            Ok(())
        })
        .unwrap();
        assert_eq!(*sent.borrow(), vec![7]);
    }

    #[test]
    fn loops_in_order_until_stopped_and_paces() {
        let a = anim(&[20, 20, 20]);
        let stop = AtomicBool::new(false);
        let sent = RefCell::new(vec![]);
        let t0 = Instant::now();
        play(&a, &stop, |f| -> Result<(), ()> {
            sent.borrow_mut().push(f[0]);
            if sent.borrow().len() == 7 {
                stop.store(true, Ordering::Relaxed);
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(*sent.borrow(), vec![0, 1, 2, 0, 1, 2, 0]);
        // 6 full 20 ms delays must have elapsed before the 7th frame.
        assert!(t0.elapsed() >= Duration::from_millis(115), "{:?}", t0.elapsed());
    }

    #[test]
    fn slow_sends_skip_frames_to_keep_pace() {
        let a = anim(&[10; 20]); // 200 ms per loop
        let stop = AtomicBool::new(false);
        let count = RefCell::new(0u32);
        let t0 = Instant::now();
        play(&a, &stop, |_| -> Result<(), ()> {
            std::thread::sleep(Duration::from_millis(30)); // 3x slower than the frame delay
            *count.borrow_mut() += 1;
            if t0.elapsed() > Duration::from_millis(400) {
                stop.store(true, Ordering::Relaxed);
            }
            Ok(())
        })
        .unwrap();
        // Real time is kept: roughly 400 ms / 30 ms sends, nowhere near 40 frames' worth.
        assert!(*count.borrow() <= 16, "sent {}", count.borrow());
    }

    #[test]
    fn send_error_propagates() {
        let a = anim(&[10, 10]);
        let r = play(&a, &AtomicBool::new(false), |_| Err("boom"));
        assert_eq!(r, Err("boom"));
    }

    #[test]
    fn stop_during_sleep_returns_promptly() {
        let a = anim(&[5000, 5000]);
        let stop = AtomicBool::new(false);
        let t0 = Instant::now();
        play(&a, &stop, |_| -> Result<(), ()> {
            stop.store(true, Ordering::Relaxed);
            Ok(())
        })
        .unwrap();
        assert!(t0.elapsed() < Duration::from_millis(500));
    }
}
