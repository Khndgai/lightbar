//! Motion. Values are pulled to their target by a spring: they start gently,
//! speed up, settle softly, and can change direction at any moment. Frames are
//! drawn in step with the screen, and only while something is still moving.
use std::{
    cell::{Cell, RefCell},
    mem::size_of,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};
use windows::Win32::{
    Foundation::{HWND, RECT},
    Graphics::{Dwm::*, Gdi::{InvalidateRect, UpdateWindow}},
};

pub static ON: AtomicBool = AtomicBool::new(true);

/// Seconds until a movement is 90% done. Smaller is snappier.
pub const QUICK: f32 = 0.11; // hover, press, closing
pub const NORMAL: f32 = 0.17; // sliding, scrolling, opening
pub const SLOW: f32 = 0.45; // colour changes

/// A moving value.
#[derive(Default, Clone, Copy)]
pub struct Spring {
    pub at: f32,
    speed: f32,
}

impl Spring {
    pub const fn new(at: f32) -> Self {
        Spring { at, speed: 0.0 }
    }

    /// Exact spring movement over `dt`, so any refresh rate gives the same path.
    fn step(&mut self, to: f32, dt: f32, time: f32) {
        let w = 3.89 / time; // reaches 90% at `time`, without overshooting
        let d = self.at - to;
        let k = (self.speed + w * d) * dt;
        let e = (-w * dt).exp();
        self.speed = (self.speed - w * k) * e;
        self.at = to + (d + k) * e;
    }
}

/// Paces the frames of one window.
pub struct Frames {
    name: &'static str,
    last: Option<Instant>,
    dt: f32,
    period: f32,
    pub moving: bool,
    begun: Option<Instant>,
    log: Vec<(f32, f32)>, // ms since the previous frame, ms spent drawing
}

impl Frames {
    pub fn new(name: &'static str) -> Self {
        Frames { name, last: None, dt: 0.0, period: 1.0 / 60.0, moving: false, begun: None, log: vec![] }
    }

    /// Call at the start of every paint.
    pub fn begin(&mut self) {
        let now = Instant::now();
        let passed = self.last.map(|l| (now - l).as_secs_f32());
        if passed.is_none() {
            self.period = refresh_period();
        }
        // Frames appear on whole screen refreshes, so count in those. Using the
        // raw time would add its small wobble to the movement.
        let n = passed.map_or(1.0, |p| (p / self.period).round().clamp(1.0, 4.0));
        self.dt = n * self.period;
        self.begun = Some(now);
        self.moving = false;
        if LOG.with(|l| l.is_some()) {
            self.log.push((passed.unwrap_or(0.0) * 1000.0, 0.0));
        }
        self.last = Some(now);
    }

    /// Seconds since the previous frame.
    pub fn dt(&self) -> f32 {
        self.dt
    }

    /// Call when done. Returns true if another frame is needed.
    pub fn end(&mut self) -> bool {
        let first = self.log.len() <= 1;
        if let (Some(l), Some(b)) = (self.log.last_mut(), self.begun) {
            l.1 = b.elapsed().as_secs_f32() * 1000.0;
        }
        if !self.moving {
            self.last = None;
            self.write_log();
        } else if first {
            // The first frame can be slow (it sets things up). Don't let that
            // count, or the movement would skip its beginning.
            self.last = Some(Instant::now());
        }
        self.moving
    }

    /// Move `v` towards `to`; `near` is close enough to stop.
    pub fn ease(&mut self, v: &mut Spring, to: f32, time: f32, near: f32) {
        if !ON.load(Ordering::Relaxed) || ((to - v.at).abs() <= near && v.speed.abs() <= near * 20.0) {
            *v = Spring::new(to);
        } else {
            v.step(to, self.dt, time);
            self.moving = true;
        }
    }

    /// For values that go from 0 to 1.
    pub fn fade(&mut self, v: &mut Spring, on: bool, time: f32) {
        self.ease(v, on as u8 as f32, time, 0.004);
    }

    fn write_log(&mut self) {
        let frames = std::mem::take(&mut self.log);
        if frames.len() < 4 {
            return;
        }
        LOG.with(|l| {
            let Some(path) = l else { return };
            let gaps: Vec<f32> = frames[1..].iter().map(|f| f.0).collect();
            let draw: Vec<f32> = frames.iter().map(|f| f.1).collect();
            let screen = self.period * 1000.0;
            let mean = |v: &[f32]| v.iter().sum::<f32>() / v.len() as f32;
            let max = |v: &[f32]| v.iter().copied().fold(0.0, f32::max);
            let late = gaps.iter().filter(|g| **g > screen * 1.5).count();
            let line = format!(
                "{} frames={} screen={screen:.1}ms gap={:.1}/{:.1} draw={:.1}/{:.1} late={late}\n",
                self.name, frames.len(), mean(&gaps), max(&gaps), mean(&draw), max(&draw)
            );
            use std::io::Write;
            if std::fs::metadata(path).map_or(0, |m| m.len()) < 200_000 {
                if let Ok(mut f) = std::fs::OpenOptions::new().append(true).create(true).open(path) {
                    let _ = f.write_all(line.as_bytes());
                }
            }
        });
    }
}

thread_local! {
    /// Frame timings (nothing else) go to frames.log in the project folder, but
    /// only while a file called frames.on sits next to it.
    static LOG: Option<PathBuf> = {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        dir.join("frames.on").is_file().then(|| dir.join("frames.log"))
    };
    /// Windows that have animated, and whether one is painting the others.
    static WINDOWS: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
    static SHARING: Cell<bool> = const { Cell::new(false) };
}

fn refresh_period() -> f32 {
    let mut t = DWM_TIMING_INFO { cbSize: size_of::<DWM_TIMING_INFO>() as u32, ..Default::default() };
    let ok = unsafe { DwmGetCompositionTimingInfo(HWND::default(), &mut t) }.is_ok();
    let rate = t.rateRefresh; // the struct is packed, so copy it out first
    let (n, d) = (rate.uiNumerator, rate.uiDenominator);
    if ok && n > 0 && d > 0 { (d as f32 / n as f32).clamp(1.0 / 500.0, 1.0 / 24.0) } else { 1.0 / 60.0 }
}

/// Wait for the screen to refresh, then ask for the window to be painted again.
/// Input is still handled first, because painting comes last in line.
pub fn next_frame(hwnd: HWND) {
    next_frame_of(hwnd, None);
}

/// The same when only `part` of the window will change.
pub fn next_frame_of(hwnd: HWND, part: Option<RECT>) {
    let id = hwnd.0 as isize;
    unsafe {
        if !SHARING.get() {
            // Windows always paints the top window first, so with two of them
            // moving the lower one would never get a turn. Paint it now, as
            // part of this same frame. (Does nothing if it has no changes.)
            SHARING.set(true);
            for other in WINDOWS.with_borrow(|w| w.clone()) {
                if other != id {
                    let _ = UpdateWindow(HWND(other as _));
                }
            }
            SHARING.set(false);
            let _ = DwmFlush();
        }
        WINDOWS.with_borrow_mut(|w| {
            if !w.contains(&id) {
                w.push(id);
            }
        });
        let _ = InvalidateRect(Some(hwnd), part.as_ref().map(|r| r as *const _), false);
    }
}

/// Call when a window that may have moved is gone.
pub fn forget(hwnd: HWND) {
    WINDOWS.with_borrow_mut(|w| w.retain(|h| *h != hwnd.0 as isize));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smooth_quick_and_the_same_at_any_refresh_rate() {
        for hz in [60.0, 75.0, 144.0, 240.0] {
            let (mut s, mut t, mut before, mut top) = (Spring::default(), 0.0, 0.0, 0.0f32);
            let mut reached = 0.0;
            while t < 0.6 {
                s.step(1.0, 1.0 / hz, NORMAL);
                t += 1.0 / hz;
                assert!(s.at >= before && s.at <= 1.0001); // never back, never past
                top = top.max(s.at - before);
                before = s.at;
                if reached == 0.0 && s.at >= 0.9 {
                    reached = t;
                }
            }
            assert!((reached - NORMAL).abs() < 1.5 / hz, "{hz} {reached}");
            assert!(top < 9.0 / hz, "{hz} biggest step {top}"); // no sudden jumps
        }
    }
}
