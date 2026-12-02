//! Critically damped spring for smooth Overview zoom-out and camera gliding.
//!
//! Pure math, zero wall-clock dependency — steps cleanly on fixed `dt` in both
//! live GPUI frames and deterministic headless tests.

#[derive(Clone, Copy, Debug)]
pub struct Spring {
    pub value: f32,
    pub target: f32,
    pub velocity: f32,
    pub stiffness: f32,
    pub damping: f32,
    pub epsilon: f32,
}

impl Spring {
    /// Critically damped spring (`damping = 2 * sqrt(stiffness)`).
    pub fn critically_damped(initial: f32, stiffness: f32, epsilon: f32) -> Self {
        Self {
            value: initial,
            target: initial,
            velocity: 0.0,
            stiffness,
            damping: 2.0 * stiffness.sqrt(),
            epsilon,
        }
    }

    pub fn set_target(&mut self, target: f32) {
        self.target = target;
    }

    pub fn snap(&mut self, value: f32) {
        self.value = value;
        self.target = value;
        self.velocity = 0.0;
    }

    pub fn is_settled(&self) -> bool {
        (self.target - self.value).abs() <= self.epsilon && self.velocity.abs() <= self.epsilon * 2.0
    }

    /// Advances the spring by `dt_secs` (clamped for stability). Returns `true`
    /// while motion is still active.
    pub fn step(&mut self, dt_secs: f32) -> bool {
        if self.is_settled() {
            self.value = self.target;
            self.velocity = 0.0;
            return false;
        }
        let dt = dt_secs.clamp(0.001, 0.05);
        // Two semi-implicit substeps keep high-stiffness springs rock solid.
        let sub = dt * 0.5;
        for _ in 0..2 {
            let force = -self.stiffness * (self.value - self.target) - self.damping * self.velocity;
            self.velocity += force * sub;
            self.value += self.velocity * sub;
        }
        if self.is_settled() {
            self.value = self.target;
            self.velocity = 0.0;
            false
        } else {
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn critically_damped_spring_converges_without_overshoot() {
        let mut s = Spring::critically_damped(0.0, 420.0, 0.001);
        s.set_target(1.0);
        let mut max_val = 0.0_f32;
        for _ in 0..120 {
            s.step(1.0 / 60.0);
            max_val = max_val.max(s.value);
        }
        assert!(s.is_settled());
        assert!((s.value - 1.0).abs() < 0.002);
        assert!(max_val <= 1.01);
    }
}
