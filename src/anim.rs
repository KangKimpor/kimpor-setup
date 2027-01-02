//! Interruptible springs. Nothing in the UI uses fixed-duration tweens, so every animation can be
//! redirected mid-flight without a jump.

#[derive(Clone, Copy, Debug)]
pub struct Spring {
    pub x: f32,
    pub v: f32,
    pub to: f32,
    /// Angular frequency (rad/s): higher is snappier.
    w: f32,
    /// Damping ratio: 1 settles without overshoot.
    z: f32,
}

impl Spring {
    pub fn new(x: f32, w: f32, z: f32) -> Self {
        Self { x, v: 0.0, to: x, w, z }
    }

    pub fn set(&mut self, x: f32) {
        (self.x, self.to, self.v) = (x, x, 0.0);
    }

    pub fn resting(&self) -> bool {
        self.x == self.to && self.v == 0.0
    }

    /// Advances by `dt` seconds using the exact damped harmonic oscillator solution, so motion
    /// is identical at any refresh rate. Returns true while still moving.
    pub fn step(&mut self, dt: f32) -> bool {
        if self.resting() {
            return false;
        }
        let dt = dt.max(0.0);
        if dt == 0.0 {
            return true;
        }
        let dx = self.x - self.to;
        let v0 = self.v;
        let w = self.w;
        let z = self.z;
        let (nx, nv) = if z < 1.0 - 1e-4 {
            // Underdamped
            let s = (1.0 - z * z).sqrt();
            let wd = w * s;
            let e = (-z * w * dt).exp();
            let (sin, cos) = (wd * dt).sin_cos();
            let b = (v0 + z * w * dx) / wd;
            let pos = e * (dx * cos + b * sin);
            let vel = e * ((-z * w * dx + wd * b) * cos + (-z * w * b - wd * dx) * sin);
            (self.to + pos, vel)
        } else if z > 1.0 + 1e-4 {
            // Overdamped
            let s = (z * z - 1.0).sqrt();
            let r1 = -w * (z - s);
            let r2 = -w * (z + s);
            let c2 = (v0 - r1 * dx) / (r2 - r1);
            let c1 = dx - c2;
            let e1 = (r1 * dt).exp();
            let e2 = (r2 * dt).exp();
            (self.to + c1 * e1 + c2 * e2, c1 * r1 * e1 + c2 * r2 * e2)
        } else {
            // Critically damped
            let e = (-w * dt).exp();
            let c = v0 + w * dx;
            let pos = e * (dx + c * dt);
            let vel = e * (v0 - c * w * dt);
            (self.to + pos, vel)
        };
        (self.x, self.v) = (nx, nv);
        // All springs run on unit-ish or pixel ranges; both are invisible below this.
        if (self.x - self.to).abs() < 0.002 && self.v.abs() < 0.02 {
            self.set(self.to);
        }
        true
    }
}

pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

pub fn smooth(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settles_exactly_and_stops() {
        let mut s = Spring::new(0.0, 20.0, 0.8);
        s.to = 1.0;
        let mut frames = 0;
        while s.step(1.0 / 60.0) {
            frames += 1;
            assert!(frames < 200, "never settled: {s:?}");
        }
        assert_eq!((s.x, s.v), (1.0, 0.0));
    }

    #[test]
    fn survives_a_long_stall() {
        let mut s = Spring::new(0.0, 40.0, 0.7);
        s.to = 100.0;
        s.step(0.1);
        assert!(s.x.is_finite() && s.x.abs() < 200.0);
    }

    #[test]
    fn frame_rate_independent() {
        for z in [0.7, 1.0, 1.3] {
            let run = |hz: u32| {
                let mut s = Spring::new(0.0, 26.0, z);
                s.to = 100.0;
                let dt = 1.0 / hz as f32;
                for _ in 0..(hz / 10) {
                    s.step(dt);
                }
                (s.x, s.v)
            };
            let (x60, v60) = run(60);
            let (x120, v120) = run(120);
            let (x165, v165) = run(165);
            assert!((x60 - x120).abs() < 0.05 && (v60 - v120).abs() < 0.5, "z={z}: 60={x60},{v60} 120={x120},{v120}");
            // 165/10 = 16 steps (0.09697s) vs 0.1s; compare with exact time using dt = 0.1 / 16.
            let mut s165 = Spring::new(0.0, 26.0, z);
            s165.to = 100.0;
            for _ in 0..16 {
                s165.step(0.1 / 16.0);
            }
            assert!((x60 - s165.x).abs() < 0.05 && (v60 - s165.v).abs() < 0.5, "z={z}: 60={x60},{v60} 16={}", s165.x);
            assert!(x165.is_finite() && v165.is_finite());
        }
    }
}
