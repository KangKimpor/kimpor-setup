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

    /// Advances by `dt` seconds. Returns true while still moving.
    pub fn step(&mut self, dt: f32) -> bool {
        if self.resting() {
            return false;
        }
        let n = (dt / 0.004).ceil().max(1.0);
        let h = dt / n;
        for _ in 0..n as u32 {
            let a = -self.w * self.w * (self.x - self.to) - 2.0 * self.z * self.w * self.v;
            self.v += a * h;
            self.x += self.v * h;
        }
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
}
