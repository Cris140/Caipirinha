//! `CAIPI_RESET_TEST` (a measurement, off): has the title make its renderer's
//! resources again at set times, with nobody at the menu, and says how long
//! the frames are before and after each.
//!
//! Value: steps split by commas, each `<seconds>:<what>`, the seconds
//! counted from the first upscaled frame. `same` raises the title's request
//! for its frame reset with nothing changed; a number asks for that render
//! scale, as a change in the menu does (`120:same,240:0.5,300:0.6667`); a
//! size asks for that output size, which needs `CAIPI_LIVE_RESOLUTION=1`
//! (`120:1920x1080,180:2560x1440`); `fg0` to `fg5` that many generated
//! frames to each of the title's, as the menu does (no reset).
//! With the camera still, frames that stay longer behind `same`, or behind a
//! scale and back, are what a reset costs for the rest of the run.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// Left out behind each step: the title's histories and streaming settle.
const SETTLE: f64 = 20.0;

#[derive(Clone, Copy, PartialEq, Debug)]
enum What {
    Same,
    Scale(f64),
    Output(u32, u32),
    Generated(u32),
}

fn parse(value: &str) -> Option<Vec<(f64, What)>> {
    let steps: Option<Vec<_>> = value
        .split(',')
        .map(|step| {
            let (at, what) = step.trim().split_once(':')?;
            let at: f64 = at.trim().parse().ok()?;
            let what = match what.trim() {
                w if w.eq_ignore_ascii_case("same") => What::Same,
                w if w.starts_with("fg") => What::Generated(w[2..].parse().ok().filter(|n| *n <= 5)?),
                w if w.contains('x') => {
                    let (w, h) = w.split_once('x')?;
                    What::Output(w.parse().ok()?, h.parse().ok()?)
                }
                w => What::Scale(w.parse().ok().filter(|s| (0.2..=1.0).contains(s))?),
            };
            Some((at, what))
        })
        .collect();
    steps.filter(|s| !s.is_empty() && s.windows(2).all(|w| w[0].0 < w[1].0))
}

fn steps() -> Option<&'static [(f64, What)]> {
    static STEPS: OnceLock<Option<Vec<(f64, What)>>> = OnceLock::new();
    STEPS.get_or_init(|| parse(&std::env::var("CAIPI_RESET_TEST").ok()?)).as_deref()
}

struct Run {
    began: Instant,
    last: Instant,
    next: usize,
    /// The stretch under way: what began it, from when its frames count.
    name: String,
    from: f64,
    frames: Vec<f64>,
}

/// The title's request is to be raised with nothing changed.
static DUE: AtomicBool = AtomicBool::new(false);
/// An output size to be asked for (width << 32 | height); 0: none.
static OUTPUT: AtomicU64 = AtomicU64::new(0);

/// The output size a step asks for, once: the settings' part of the test
/// gives it to the title as the menu would. Nothing asked: one load.
pub fn output_size_due() -> Option<(u32, u32)> {
    if OUTPUT.load(Relaxed) == 0 {
        return None;
    }
    let size = OUTPUT.swap(0, Relaxed);
    Some(((size >> 32) as u32, size as u32))
}

/// The render thread begins a frame: whether the request for the frame
/// reset is to be raised for a `same` step not taken yet.
pub(crate) fn frame() -> bool {
    let Some(steps) = steps() else { return false };
    static RUN: Mutex<Option<Run>> = Mutex::new(None);
    if crate::dlss::upscaled() == 0 {
        return false;
    }
    let now = Instant::now();
    let mut run = RUN.lock().unwrap_or_else(|e| e.into_inner());
    let run = run.get_or_insert_with(|| Run {
        began: now,
        last: now,
        next: 0,
        name: "the start".to_owned(),
        from: SETTLE,
        frames: Vec::new(),
    });
    let t = (now - run.began).as_secs_f64();
    if t > run.from {
        run.frames.push((now - run.last).as_secs_f64() * 1e3);
    }
    run.last = now;
    if let Some(&(_, what)) = steps.get(run.next).filter(|s| t >= s.0) {
        say(run, t);
        run.next += 1;
        run.from = t + SETTLE;
        match what {
            What::Same => {
                run.name = "a reset with nothing changed".to_owned();
                DUE.store(true, Relaxed);
            }
            What::Scale(scale) => {
                run.name = format!("a reset to scale {scale}");
                crate::dlss::ask_scale(scale);
            }
            What::Output(w, h) => {
                run.name = format!("a reset to an output of {w}x{h}");
                OUTPUT.store(u64::from(w) << 32 | u64::from(h), Relaxed);
            }
            What::Generated(n) => {
                run.name = format!("{n} generated frames to each");
                crate::dlssfg::ask(n);
            }
        }
        tracing::info!("reset test (CAIPI_RESET_TEST): {} asked for at {t:.0} s", run.name);
    } else if run.frames.len() >= 1500 {
        say(run, t);
    }
    DUE.load(Relaxed)
}

/// The stretch's frames so far, and a new one of the same name.
fn say(run: &mut Run, t: f64) {
    let mut v = std::mem::take(&mut run.frames);
    if v.len() < 100 {
        return;
    }
    let mean = v.iter().sum::<f64>() / v.len() as f64;
    v.sort_unstable_by(f64::total_cmp);
    tracing::info!(
        "reset test (CAIPI_RESET_TEST): behind {}, up to {t:.0} s: {mean:.2} ms a frame, median {:.2}, 95 % {:.2} ({} frames)",
        run.name,
        v[v.len() / 2],
        v[v.len() * 95 / 100],
        v.len()
    );
}

/// The title's frame reset began.
pub(crate) fn taken() {
    DUE.store(false, Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_steps_are_read_in_order() {
        assert_eq!(
            parse("120:same, 240:0.5,300:0.6667"),
            Some(vec![(120.0, What::Same), (240.0, What::Scale(0.5)), (300.0, What::Scale(0.6667))])
        );
        assert_eq!(parse("9:1920x1080"), Some(vec![(9.0, What::Output(1920, 1080))]));
        assert_eq!(parse("9:fg1,20:fg0"), Some(vec![(9.0, What::Generated(1)), (20.0, What::Generated(0))]));
        assert_eq!(parse("9:fg6"), None);
        assert_eq!(parse("9:1920x"), None);
        assert_eq!(parse("240:same,120:same"), None);
        assert_eq!(parse("10:7"), None);
        assert_eq!(parse(""), None);
    }
}
