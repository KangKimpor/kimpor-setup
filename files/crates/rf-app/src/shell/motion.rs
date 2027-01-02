//! Shared display-refresh motion, interruptible critically damped springs, frame-time tracing,
//! and optical-centring helpers for the shell and the Windows 11 taskbar.
//!
//! Rules (docs/superpowers/specs/2027-01-02-app-polish-design.md):
//! - Sampled by elapsed time, never by counting fixed timer steps.
//! - Driven by the window's `request_animation_frame()` where there is a window, or by
//!   [`run_on_vsync`] (`DwmFlush` off the UI thread) where windows are moved or polled off-window.
//! - Reversing a motion starts from its current position and velocity.
//! - With animations off, every value snaps to its target at once.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use gpui::App;

/// Fallback interval when `DwmFlush` returns instantly (e.g. composition off or headless desktop):
/// 6 ms matches a 165 Hz display without spinning the CPU.
const INSTANT_FLUSH_THRESHOLD: Duration = Duration::from_millis(1);
const FALLBACK_FRAME: Duration = Duration::from_millis(6);

/// Whether `RUSTYFILES_TRACE_FRAME` is enabled (cached once per process).
pub fn trace_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("RUSTYFILES_TRACE_FRAME")
            .ok()
            .is_some_and(|v| {
                let t = v.trim();
                !t.is_empty() && t != "0" && !t.eq_ignore_ascii_case("false") && !t.eq_ignore_ascii_case("off")
            })
    })
}

/// Summary statistics of frame-to-frame gaps (milliseconds).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameStats {
    pub frames: usize,
    pub total_ms: f32,
    pub median_ms: f32,
    pub p95_ms: f32,
    pub worst_ms: f32,
}

/// Computes median, 95th percentile, and worst frame interval from a slice of gaps (ms).
pub fn frame_stats(gaps_ms: &[f32], total_ms: f32) -> Option<FrameStats> {
    if gaps_ms.is_empty() {
        return None;
    }
    let mut sorted = gaps_ms.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let n = sorted.len();
    let median_ms = if n % 2 == 1 {
        sorted[n / 2]
    } else {
        0.5 * (sorted[n / 2 - 1] + sorted[n / 2])
    };
    let p95_idx = ((n as f32 * 0.95).ceil() as usize).saturating_sub(1).min(n - 1);
    let p95_ms = sorted[p95_idx];
    let worst_ms = sorted[n - 1];
    Some(FrameStats { frames: n + 1, total_ms, median_ms, p95_ms, worst_ms })
}

/// Lightweight per-motion frame-gap recorder behind `RUSTYFILES_TRACE_FRAME=1`.
/// Zero allocations when the environment variable is unset.
pub struct FrameTrace {
    name: &'static str,
    started: Instant,
    last: Option<Instant>,
    gaps_ms: Vec<f32>,
    finished: bool,
}

impl FrameTrace {
    pub fn new(name: &'static str) -> Self {
        Self {
            name,
            started: Instant::now(),
            last: None,
            gaps_ms: Vec::new(),
            finished: false,
        }
    }

    /// Marks one frame sample. No-op when tracing is off.
    pub fn tick(&mut self) {
        if !trace_enabled() {
            return;
        }
        let now = Instant::now();
        if let Some(prev) = self.last {
            self.gaps_ms.push(now.saturating_duration_since(prev).as_secs_f32() * 1000.0);
        }
        self.last = Some(now);
    }

    /// Logs the summary once if tracing is enabled and at least two frames were recorded.
    pub fn finish(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        if !trace_enabled() {
            return;
        }
        if let Some(s) = frame_stats(&self.gaps_ms, self.started.elapsed().as_secs_f32() * 1000.0) {
            log::info!(
                "frame trace [{}]: {} frames in {:.1} ms — median {:.2} ms, p95 {:.2} ms, worst {:.2} ms",
                self.name, s.frames, s.total_ms, s.median_ms, s.p95_ms, s.worst_ms
            );
        }
    }
}

impl Drop for FrameTrace {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Runs `step(elapsed_since_start)` on the UI thread once per display refresh (`DwmFlush` on a
/// worker thread), falling back to a 6 ms timer if `DwmFlush` returns immediately.
///
/// Stops automatically when `step` returns `false`, or when the returned `Task` is dropped.
/// If `RUSTYFILES_TRACE_FRAME=1`, records and logs median/p95/worst frame gaps under `label`.
pub fn run_on_vsync<F>(label: &'static str, cx: &mut App, mut step: F) -> gpui::Task<()>
where
    F: FnMut(Duration, &mut App) -> bool + 'static,
{
    let began = Instant::now();
    let mut trace = FrameTrace::new(label);
    cx.spawn(async move |cx| {
        loop {
            let waited = cx
                .background_executor()
                .spawn(async {
                    let at = Instant::now();
                    rf_win::dock::band_backdrop::wait_vsync();
                    at.elapsed()
                })
                .await;
            if waited < INSTANT_FLUSH_THRESHOLD {
                cx.background_executor().timer(FALLBACK_FRAME).await;
            }
            trace.tick();
            let elapsed = began.elapsed();
            let keep = cx.update(|cx| step(elapsed, cx));
            if !keep {
                break;
            }
        }
        trace.finish();
    })
}

/// Closed-form critically damped spring for scalar UI values (scale, width, position, opacity).
///
/// Because it uses the analytic solution `x(t) = target + (A + B*t) * exp(-w*t)`, late frames
/// always land exactly where they should be by then, and reversing mid-flight preserves both
/// position and velocity without jumping.
#[derive(Clone, Copy, Debug)]
pub struct Spring {
    value: f32,
    velocity: f32,
    target: f32,
    /// Natural angular frequency (rad/s). Higher settles faster:
    /// ~44 rad/s settles 99% in ~150 ms; ~74 rad/s in ~90 ms; ~38 rad/s in ~175 ms.
    omega: f32,
    /// Snapshot at the moment `target` or `snap` was last updated.
    start_value: f32,
    start_velocity: f32,
    started: Instant,
    eps: f32,
}

impl Spring {
    /// Creates a spring at rest at `initial` with settling time roughly `settle_ms`.
    pub fn new(initial: f32, settle_ms: u32) -> Self {
        let omega = omega_for_ms(settle_ms);
        Self {
            value: initial,
            velocity: 0.0,
            target: initial,
            omega,
            start_value: initial,
            start_velocity: 0.0,
            started: Instant::now(),
            eps: 0.002,
        }
    }

    pub fn with_epsilon(mut self, eps: f32) -> Self {
        self.eps = eps.max(1e-5);
        self
    }

    pub fn target(&self) -> f32 {
        self.target
    }

    /// Jumps immediately to `value` with zero velocity (used when animations are off).
    pub fn snap(&mut self, value: f32) {
        self.value = value;
        self.velocity = 0.0;
        self.target = value;
        self.start_value = value;
        self.start_velocity = 0.0;
        self.started = Instant::now();
    }

    /// Sets a new target. When `animate` is false, snaps immediately. When already moving,
    /// preserves the current sampled position and velocity at `now`.
    pub fn set_target(&mut self, target: f32, now: Instant, animate: bool) {
        if !animate {
            self.snap(target);
            return;
        }
        if (self.target - target).abs() <= self.eps * 0.25 {
            return;
        }
        let (x, v) = self.eval_at(now);
        self.value = x;
        self.velocity = v;
        self.start_value = x;
        self.start_velocity = v;
        self.target = target;
        self.started = now;
    }

    /// Current value and velocity at `now` (closed-form critically damped solution).
    pub fn eval_at(&self, now: Instant) -> (f32, f32) {
        let t = now.saturating_duration_since(self.started).as_secs_f32();
        self.eval_after(t)
    }

    /// Current value and velocity `t` seconds after the last target change.
    pub fn eval_after(&self, t: f32) -> (f32, f32) {
        let d0 = self.start_value - self.target;
        let v0 = self.start_velocity;
        if d0.abs() <= self.eps && v0.abs() <= self.eps * self.omega {
            return (self.target, 0.0);
        }
        let t = t.max(0.0);
        let w = self.omega;
        let e = (-w * t).exp();
        let a = d0;
        let b = v0 + w * d0;
        let x = self.target + (a + b * t) * e;
        let v = (b - w * (a + b * t)) * e;
        if (x - self.target).abs() <= self.eps && v.abs() <= self.eps * w {
            (self.target, 0.0)
        } else {
            (x, v)
        }
    }

    /// Samples the current value at `now` and returns it.
    pub fn sample(&mut self, now: Instant) -> f32 {
        let (x, v) = self.eval_at(now);
        self.value = x;
        self.velocity = v;
        x
    }

    /// Whether the spring is still moving at `now`.
    pub fn moving(&self, now: Instant) -> bool {
        let (x, v) = self.eval_at(now);
        (x - self.target).abs() > self.eps || v.abs() > self.eps * self.omega
    }
}

/// Natural frequency `omega` (rad/s) so a critically damped step settles ~99% within `settle_ms`.
/// `(1 + 6.64) * exp(-6.64) ≈ 0.01`, so `omega = 6.64 / (settle_ms / 1000)`.
fn omega_for_ms(settle_ms: u32) -> f32 {
    let secs = (settle_ms.max(20) as f32) / 1000.0;
    6.64 / secs
}

/// Instant-in, soft-out hover plate opacity (rule 4: hover in at once, out within 150 ms).
#[derive(Clone, Copy, Debug)]
pub struct HoverFade {
    hovered: bool,
    from: f32,
    changed: Instant,
    out_secs: f32,
}

impl HoverFade {
    pub fn new(out_ms: u32) -> Self {
        Self {
            hovered: false,
            from: 0.0,
            changed: Instant::now(),
            out_secs: (out_ms.max(1) as f32) / 1000.0,
        }
    }

    pub fn set_hovered(&mut self, hovered: bool, now: Instant, animate: bool) {
        if self.hovered == hovered {
            return;
        }
        let cur = self.value(now, animate);
        self.hovered = hovered;
        self.from = cur;
        self.changed = now;
    }

    pub fn value(&self, now: Instant, animate: bool) -> f32 {
        if self.hovered {
            return 1.0;
        }
        if !animate || self.from <= 0.002 {
            return 0.0;
        }
        let t = (now.saturating_duration_since(self.changed).as_secs_f32() / self.out_secs).clamp(0.0, 1.0);
        // Smooth ease-out fade to 0.
        let ease = 1.0 - (1.0 - t).powi(3);
        (self.from * (1.0 - ease)).max(0.0)
    }

    pub fn moving(&self, now: Instant, animate: bool) -> bool {
        !self.hovered && animate && self.from > 0.002 && self.value(now, true) > 0.002
    }
}

/// Vertical adjustment (logical px) to optically centre uppercase/digit text inside a control box
/// using the font's cap-height ratio relative to its ascent/descent metrics.
///
/// For Segoe UI Variable Text: cap height ≈ 0.70 em, ascent ≈ 0.90 em, descent ≈ 0.22 em.
/// Positive shifts down, negative shifts up.
pub fn optical_cap_offset(font_size: f32, cap_ratio: f32, ascent_ratio: f32, descent_ratio: f32) -> f32 {
    let line_center = 0.5 * (ascent_ratio - descent_ratio);
    let cap_center = 0.5 * cap_ratio;
    (line_center - cap_center) * font_size
}

/// Optical cap-height offset tuned for Segoe UI Variable Text (positive = down, negative = up).
pub fn segoe_cap_offset(font_size: f32) -> f32 {
    // Segoe UI Variable Text metrics: cap ≈ 0.70, ascent ≈ 0.90, descent ≈ 0.22 -> slight upward nudge.
    optical_cap_offset(font_size, 0.70, 0.90, 0.22)
}

/// Rounds a logical coordinate to the nearest whole device pixel at `scale` (100/125/150/200 %).
/// Only use for resting positions — never round values while moving.
pub fn optical_round(logical: f32, scale: f32) -> f32 {
    let s = if scale > 0.0 { scale } else { 1.0 };
    (logical * s).round() / s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_stats_computes_median_p95_and_worst() {
        let gaps: Vec<f32> = (1..=20).map(|i| i as f32).collect();
        let s = frame_stats(&gaps, 210.0).unwrap();
        assert_eq!(s.frames, 21);
        assert!((s.median_ms - 10.5).abs() < 1e-4);
        assert!((s.p95_ms - 19.0).abs() < 1e-4);
        assert!((s.worst_ms - 20.0).abs() < 1e-4);
        assert!(frame_stats(&[], 0.0).is_none());
    }

    #[test]
    fn spring_settles_without_overshoot_and_snaps_when_animations_off() {
        let t0 = Instant::now();
        let mut s = Spring::new(6.0, 150).with_epsilon(0.01);
        s.set_target(16.0, t0, true);
        let mut prev = 6.0;
        for ms in (5..=250).step_by(5) {
            let (x, _) = s.eval_after(ms as f32 / 1000.0);
            assert!(x >= prev - 0.001, "monotonic rise: {prev} -> {x} at {ms} ms");
            assert!(x <= 16.001, "no overshoot: {x} at {ms} ms");
            prev = x;
        }
        assert_eq!(prev, 16.0);

        s.set_target(6.0, t0, false);
        assert_eq!(s.sample(t0), 6.0);
        assert!(!s.moving(t0));
    }

    #[test]
    fn spring_reverses_smoothly_from_mid_flight_without_jumping() {
        let t0 = Instant::now();
        let mut s = Spring::new(0.0, 160);
        s.set_target(1.0, t0, true);
        let mid = t0 + Duration::from_millis(45);
        let (pos_before, vel_before) = s.eval_at(mid);
        assert!(pos_before > 0.1 && pos_before < 0.9);
        assert!(vel_before > 0.0);

        s.set_target(0.0, mid, true);
        let (pos_after, vel_after) = s.eval_at(mid);
        assert!((pos_after - pos_before).abs() < 1e-4, "reversal keeps position");
        assert!((vel_after - vel_before).abs() < 1e-4, "reversal keeps velocity");
        // Velocity turns negative shortly after and settles cleanly at 0.
        let (end, _) = s.eval_after(0.4);
        assert_eq!(end, 0.0);
    }

    #[test]
    fn hover_fade_enters_instantly_and_exits_softly() {
        let t0 = Instant::now();
        let mut h = HoverFade::new(140);
        assert_eq!(h.value(t0, true), 0.0);
        h.set_hovered(true, t0, true);
        assert_eq!(h.value(t0, true), 1.0, "hover in is instant");
        assert!(!h.moving(t0, true));

        let t1 = t0 + Duration::from_millis(100);
        h.set_hovered(false, t1, true);
        let mid = h.value(t1 + Duration::from_millis(70), true);
        assert!(mid > 0.05 && mid < 0.95, "hover out fades softly: {mid}");
        assert!(h.moving(t1 + Duration::from_millis(70), true));
        assert_eq!(h.value(t1 + Duration::from_millis(140), true), 0.0);
        assert!(!h.moving(t1 + Duration::from_millis(140), true));

        h.set_hovered(true, t1, true);
        h.set_hovered(false, t1, false);
        assert_eq!(h.value(t1, false), 0.0, "off snaps instantly");
    }

    #[test]
    fn optical_helpers_round_at_common_scales() {
        assert!((optical_round(12.3, 1.0) - 12.0).abs() < 1e-5);
        assert!((optical_round(12.3, 1.25) - 12.0).abs() < 1e-5);
        assert!((optical_round(12.5, 1.25) - 12.8).abs() < 1e-5);
        assert!((optical_round(12.3, 1.5) - 12.0).abs() < 1e-5);
        assert!((optical_round(12.25, 2.0) - 12.5).abs() < 1e-5);
        let off = segoe_cap_offset(12.0);
        assert!(off.abs() < 1.0, "cap-height adjustment stays subtle: {off}");
    }
}
