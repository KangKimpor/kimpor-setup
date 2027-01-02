//! Sample at the elapsed time. The caller owns the clock and requests frames only while moving.

use std::time::{Duration, Instant};

use crate::tokens::motion::REVEAL;

/// The same ease-out for opacity and for a control moving between two positions.
#[inline]
pub fn fade(from: f32, to: f32, elapsed: Duration, duration: Duration, animate: bool) -> f32 {
    if !animate || elapsed >= duration {
        return to;
    }
    let t = elapsed.as_secs_f32() / duration.as_secs_f32();
    from + (to - from) * (1.0 - (1.0 - t).powi(3))
}

/// Fraction of the distance still to travel on a critically damped reveal.
/// Start already moving and settle without overshooting, even after a missed frame.
#[inline]
pub fn reveal_remaining(seconds: f32, animate: bool) -> f32 {
    if !animate || seconds >= REVEAL.as_secs_f32() {
        return 0.;
    }
    let t = seconds.max(0.) / REVEAL.as_secs_f32();
    (1. + 5.6 * t) * (-7. * t).exp()
}

/// A single time-based scalar animation (reversible mid-flight without jumping).
/// Shared by sliding tabs, switches, highlight capsules, and tree glides.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Track {
    from: f32,
    to: f32,
    since: Option<Instant>,
    duration: Duration,
}

impl Track {
    #[inline]
    pub const fn at(value: f32, duration: Duration) -> Self {
        Self { from: value, to: value, since: None, duration }
    }

    #[inline]
    pub fn target(&self) -> f32 {
        self.to
    }

    #[inline]
    pub fn value(&self, now: Instant, animate: bool) -> f32 {
        match self.since {
            None => self.to,
            Some(s) => fade(self.from, self.to, now.saturating_duration_since(s), self.duration, animate),
        }
    }

    #[inline]
    pub fn running(&self, now: Instant, animate: bool) -> bool {
        animate && self.since.is_some_and(|s| now.saturating_duration_since(s) < self.duration)
    }

    /// Re-targets the track from its current position; never jumps if reversed mid-motion.
    #[inline]
    pub fn aim(&mut self, to: f32, now: Instant, animate: bool) -> f32 {
        if (to - self.to).abs() > 0.001 {
            if animate {
                self.from = self.value(now, true);
                self.to = to;
                self.since = Some(now);
            } else {
                self.jump(to);
            }
        }
        self.value(now, animate)
    }

    #[inline]
    pub fn jump(&mut self, to: f32) {
        self.from = to;
        self.to = to;
        self.since = None;
    }
}

/// Closed-form critically damped 1D spring. Exact at any refresh rate (60/120/165 Hz) and
/// interruptible while keeping velocity when re-targeted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spring1D {
    pos: f32,
    vel: f32,
    target: f32,
    /// Natural angular frequency (rad/s). Higher settles faster; ~26 settles in ~220 ms.
    omega: f32,
    at: Instant,
}

impl Spring1D {
    pub fn new(value: f32, omega: f32, now: Instant) -> Self {
        Self { pos: value, vel: 0.0, target: value, omega: omega.max(1.0), at: now }
    }

    pub fn set_target(&mut self, target: f32, now: Instant, animate: bool) {
        self.advance(now, animate);
        if !animate {
            self.pos = target;
            self.vel = 0.0;
            self.target = target;
            self.at = now;
            return;
        }
        self.target = target;
    }

    pub fn value(&mut self, now: Instant, animate: bool) -> f32 {
        self.advance(now, animate);
        self.pos
    }

    pub fn running(&self, now: Instant, animate: bool) -> bool {
        if !animate {
            return false;
        }
        let mut copy = *self;
        copy.advance(now, true);
        (copy.pos - copy.target).abs() > 0.002 || copy.vel.abs() > 0.01
    }

    fn advance(&mut self, now: Instant, animate: bool) {
        if !animate {
            self.pos = self.target;
            self.vel = 0.0;
            self.at = now;
            return;
        }
        let dt = now.saturating_duration_since(self.at).as_secs_f32().min(0.1);
        self.at = now;
        if dt <= 0.0 {
            return;
        }
        // Analytical solution for x'' + 2*w*x' + w^2*x = 0 where x = pos - target.
        let w = self.omega;
        let x0 = self.pos - self.target;
        let v0 = self.vel;
        let exp = (-w * dt).exp();
        let c = v0 + w * x0;
        let x = (x0 + c * dt) * exp;
        let v = (v0 - w * c * dt) * exp;
        if x.abs() <= 0.001 && v.abs() <= 0.005 {
            self.pos = self.target;
            self.vel = 0.0;
        } else {
            self.pos = self.target + x;
            self.vel = v;
        }
    }
}

/// Damped horizontal shake offset (px) for actions that cannot be performed (<= 250 ms).
#[inline]
pub fn shake_offset(elapsed: Duration, duration: Duration, amplitude: f32, animate: bool) -> f32 {
    if !animate || duration.is_zero() || elapsed >= duration {
        return 0.0;
    }
    let t = (elapsed.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0);
    let decay = (1.0 - t) * (1.0 - t);
    (t * std::f32::consts::TAU * 3.0).sin() * amplitude * decay
}

/// Opacity for a brief confirmation highlight (fast rise in the first 12 %, smooth ease-out decay).
#[inline]
pub fn flash_alpha(elapsed: Duration, duration: Duration, peak: f32, animate: bool) -> f32 {
    if !animate || duration.is_zero() || elapsed >= duration {
        return 0.0;
    }
    let t = (elapsed.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0);
    if t < 0.12 {
        peak * (t / 0.12)
    } else {
        let rest = (t - 0.12) / 0.88;
        peak * (1.0 - rest) * (1.0 - rest)
    }
}

/// Returns true when the pointer is moving from `prev` toward an open submenu's vertical edge
/// inside the safe triangle formed by `prev` and the submenu's near corners, so cutting the
/// corner diagonally never flickers or closes the submenu prematurely.
pub fn safe_triangle(
    cursor: (f32, f32),
    prev: (f32, f32),
    sub_left: f32,
    sub_right: f32,
    sub_top: f32,
    sub_bottom: f32,
) -> bool {
    let sub_is_right = sub_left >= prev.0;
    let moving_toward = if sub_is_right { cursor.0 > prev.0 } else { cursor.0 < prev.0 };
    if !moving_toward {
        return false;
    }
    let edge_x = if sub_is_right { sub_left } else { sub_right };
    let dx_total = edge_x - prev.0;
    if dx_total.abs() < 1.0 {
        return false;
    }
    let t = ((cursor.0 - prev.0) / dx_total).clamp(0.0, 1.0);
    let y_min = prev.1 + (sub_top - prev.1) * t - 4.0;
    let y_max = prev.1 + (sub_bottom - prev.1) * t + 4.0;
    cursor.1 >= y_min && cursor.1 <= y_max
}

#[cfg(test)]
mod tests {
    use super::{Spring1D, Track, fade, flash_alpha, reveal_remaining, safe_triangle, shake_offset};
    use crate::tokens::motion::{QUICK, REVEAL, SHAKE};
    use std::time::{Duration, Instant};

    #[test]
    fn fades_finish_exactly_even_when_disabled_or_instant() {
        assert_eq!(fade(1., 0., QUICK / 2, QUICK, true), 0.125);
        assert_eq!(fade(0., 1., QUICK, QUICK, true), 1.);
        assert_eq!(fade(0., 1., Duration::ZERO, QUICK, false), 1.);
        assert_eq!(fade(1., 0., Duration::ZERO, Duration::ZERO, true), 0.);
    }

    #[test]
    fn reveal_settles_without_bouncing() {
        let end = REVEAL.as_secs_f32();
        assert_eq!(reveal_remaining(0., false), 0.);
        assert_eq!(reveal_remaining(0., true), 1.);
        let mut previous = 1.;
        for i in 1..=100 {
            let remaining = reveal_remaining(end * (i as f32 / 100.), true);
            assert!((0.0..=previous).contains(&remaining));
            previous = remaining;
        }
        assert_eq!(previous, 0.);
    }

    #[test]
    fn track_reverses_from_its_current_position() {
        let t0 = Instant::now();
        let mut tr = Track::at(0.0, QUICK);
        assert!(!tr.running(t0, true));
        assert_eq!(tr.aim(100.0, t0, true), 0.0);
        assert!(tr.running(t0 + QUICK / 2, true));
        let mid = tr.value(t0 + QUICK / 2, true);
        let back = tr.aim(0.0, t0 + QUICK / 2, true);
        assert!((mid - back).abs() < 1e-4);
        assert_eq!(tr.value(t0 + QUICK / 2 + QUICK, true), 0.0);
        assert_eq!(tr.aim(50.0, t0, false), 50.0);
        assert!(!tr.running(t0, false));
    }

    #[test]
    fn spring_is_frame_rate_independent_and_critically_damped() {
        let t0 = Instant::now();
        let mut s_hi = Spring1D::new(0.0, 26.0, t0);
        let mut s_lo = Spring1D::new(0.0, 26.0, t0);
        s_hi.set_target(1.0, t0, true);
        s_lo.set_target(1.0, t0, true);
        for step in 1..=10 {
            let v = s_hi.value(t0 + Duration::from_millis(step * 6), true);
            assert!(v <= 1.0001, "overshoot at step {step}: {v}");
        }
        // Step s_hi by 6 ms intervals (165 Hz) and s_lo by 30 ms intervals (below the 100 ms hitch clamp).
        for step in 11..=20 {
            s_hi.value(t0 + Duration::from_millis(step * 6), true);
        }
        for step in 1..=4 {
            s_lo.value(t0 + Duration::from_millis(step * 30), true);
        }
        let v_hi = s_hi.value(t0 + Duration::from_millis(120), true);
        let v_lo = s_lo.value(t0 + Duration::from_millis(120), true);
        assert!((v_hi - v_lo).abs() < 1e-4, "dt-independent: {v_hi} vs {v_lo}");
        for k in 1..=20 {
            s_hi.value(t0 + Duration::from_millis(120 + k * 50), true);
        }
        assert_eq!(s_hi.value(t0 + Duration::from_millis(1120), true), 1.0);
        s_lo.set_target(0.0, t0, false);
        assert_eq!(s_lo.value(t0, false), 0.0);
    }

    #[test]
    fn shake_and_flash_settle_to_zero() {
        assert_eq!(shake_offset(Duration::ZERO, SHAKE, 6.0, true), 0.0);
        assert_ne!(shake_offset(Duration::from_millis(20), SHAKE, 6.0, true), 0.0);
        assert_eq!(shake_offset(SHAKE, SHAKE, 6.0, true), 0.0);
        assert_eq!(shake_offset(Duration::from_millis(20), SHAKE, 6.0, false), 0.0);

        let d = Duration::from_millis(900);
        assert_eq!(flash_alpha(Duration::ZERO, d, 0.2, true), 0.0);
        assert!((flash_alpha(Duration::from_millis(108), d, 0.2, true) - 0.2).abs() < 1e-3);
        assert_eq!(flash_alpha(d, d, 0.2, true), 0.0);
        assert_eq!(flash_alpha(Duration::from_millis(108), d, 0.2, false), 0.0);
    }

    #[test]
    fn safe_triangle_holds_submenu_when_cutting_corner() {
        // Submenu opens to the right at x=200..400, y=50..300. Pointer moves diagonally from (120, 100) toward (210, 220).
        assert!(safe_triangle((160.0, 160.0), (120.0, 100.0), 200.0, 400.0, 50.0, 300.0));
        // Moving straight down away from submenu or moving left away from it does not hold.
        assert!(!safe_triangle((120.0, 220.0), (120.0, 100.0), 200.0, 400.0, 50.0, 300.0));
        assert!(!safe_triangle((90.0, 110.0), (120.0, 100.0), 200.0, 400.0, 50.0, 300.0));
        // Left-side submenu works symmetrically.
        assert!(safe_triangle((140.0, 160.0), (180.0, 100.0), 0.0, 100.0, 50.0, 300.0));
    }
}
