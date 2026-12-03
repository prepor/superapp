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
    /// Non-finite or non-positive parameters are sanitized to safe defaults.
    pub fn critically_damped(initial: f32, stiffness: f32, epsilon: f32) -> Self {
        let initial = if initial.is_finite() { initial } else { 0.0 };
        let stiffness = if stiffness.is_finite() && stiffness > 0.0 {
            stiffness
        } else {
            1.0
        };
        let epsilon = if epsilon.is_finite() && epsilon > 0.0 {
            epsilon
        } else {
            1e-4
        };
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
        if target.is_finite() {
            self.target = target;
        }
    }

    pub fn snap(&mut self, value: f32) {
        let value = if value.is_finite() { value } else { 0.0 };
        self.value = value;
        self.target = value;
        self.velocity = 0.0;
    }

    pub fn is_settled(&self) -> bool {
        if !self.value.is_finite() || !self.target.is_finite() || !self.velocity.is_finite() {
            return true;
        }
        (self.target - self.value).abs() <= self.epsilon && self.velocity.abs() <= self.epsilon * 2.0
    }

    /// Advances the spring by `dt_secs` using closed-form critically damped integration
    /// (unconditionally stable, zero overshoot). Returns `true` while motion is still active.
    pub fn step(&mut self, dt_secs: f32) -> bool {
        if !self.value.is_finite() || !self.target.is_finite() || !self.velocity.is_finite() {
            let safe = if self.target.is_finite() {
                self.target
            } else {
                0.0
            };
            self.snap(safe);
            return false;
        }
        if self.is_settled() {
            self.value = self.target;
            self.velocity = 0.0;
            return false;
        }
        if !dt_secs.is_finite() || dt_secs <= 0.0 {
            return true;
        }
        let dt = dt_secs.clamp(0.0001, 0.05);
        let omega = if self.stiffness.is_finite() && self.stiffness > 0.0 {
            self.stiffness.sqrt()
        } else {
            1.0
        };
        let x0 = self.value - self.target;
        let v0 = self.velocity;
        let b = v0 + omega * x0;
        let decay = (-omega * dt).exp();
        self.value = self.target + decay * (x0 + b * dt);
        self.velocity = decay * (v0 - omega * b * dt);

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
        assert!(max_val <= 1.0 + 1e-5);
    }

    #[test]
    fn spring_handles_invalid_parameters_and_reverse_direction() {
        let mut s = Spring::critically_damped(f32::NAN, -10.0, 0.0);
        assert_eq!(s.value, 0.0);
        s.set_target(f32::INFINITY);
        assert_eq!(s.target, 0.0);

        let mut rev = Spring::critically_damped(1.0, 420.0, 0.001);
        rev.set_target(0.0);
        assert!(rev.step(f32::NAN));
        assert!(rev.value.is_finite());
        let mut min_val = 1.0_f32;
        for _ in 0..120 {
            rev.step(1.0 / 60.0);
            min_val = min_val.min(rev.value);
        }
        assert!(rev.is_settled());
        assert!(min_val >= -1e-5);
    }
}
