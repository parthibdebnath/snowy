//! Spring physics for the panel, field and filter circle motion.

#[derive(Clone, Copy, Debug)]
pub struct Spring {
    pub value: f32,
    pub velocity: f32,
    pub target: f32,
    pub stiffness: f32,
    pub damping: f32,
}

impl Spring {
    pub const fn new(value: f32, stiffness: f32, damping: f32) -> Self {
        Self { value, velocity: 0.0, target: value, stiffness, damping }
    }

    pub fn snap(&mut self, value: f32) {
        self.value = value;
        self.target = value;
        self.velocity = 0.0;
    }

    pub fn step(&mut self, dt: f32) {
        // Fixed substeps stay stable however long the previous frame took.
        let mut left = dt.min(0.05);
        while left > 0.0 {
            let h = left.min(1.0 / 240.0);
            let accel = (self.target - self.value) * self.stiffness - self.velocity * self.damping;
            self.velocity += accel * h;
            self.value += self.velocity * h;
            left -= h;
        }
        if self.settled() {
            self.value = self.target;
            self.velocity = 0.0;
        }
    }

    pub fn settled(&self) -> bool {
        (self.target - self.value).abs() < 0.002 && self.velocity.abs() < 0.02
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converges_exactly_on_target() {
        let mut s = Spring::new(0.0, 400.0, 40.0);
        s.target = 100.0;
        for _ in 0..600 {
            s.step(1.0 / 60.0);
        }
        assert_eq!(s.value, 100.0);
        assert!(s.settled());
    }

    #[test]
    fn long_frames_do_not_explode() {
        let mut s = Spring::new(0.0, 900.0, 30.0);
        s.target = 1.0;
        for _ in 0..50 {
            s.step(10.0);
        }
        assert!(s.value.is_finite());
    }
}
