#![allow(dead_code)]

use std::time::Instant;

/// Critically/under-damped harmonic spring oscillator for macOS-style motion.
#[derive(Debug, Clone)]
pub struct Spring {
    pub value: f32,
    pub velocity: f32,
    pub target: f32,
    pub stiffness: f32,
    pub damping: f32,
    pub mass: f32,
}

impl Spring {
    pub fn new(initial: f32, stiffness: f32, damping: f32) -> Self {
        Self {
            value: initial,
            velocity: 0.0,
            target: initial,
            stiffness,
            damping,
            mass: 1.0,
        }
    }

    pub fn dock_scale(initial: f32) -> Self {
        Self::new(initial, 420.0, 32.0)
    }

    pub fn snappy(initial: f32) -> Self {
        Self::new(initial, 480.0, 36.0)
    }

    pub fn bounce(initial: f32) -> Self {
        Self::new(initial, 360.0, 20.0)
    }

    pub fn modal(initial: f32) -> Self {
        Self::new(initial, 440.0, 34.0)
    }

    pub fn retune(&mut self, stiffness: f32, damping: f32) {
        self.stiffness = stiffness.clamp(80.0, 1200.0);
        self.damping = damping.clamp(8.0, 120.0);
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
        (self.value - self.target).abs() < 0.001 && self.velocity.abs() < 0.001
    }

    /// Advance the spring by `dt_secs` using sub-stepped semi-implicit integration
    /// so stiff springs remain unconditionally stable at any display refresh rate.
    /// Returns `true` if still animating.
    pub fn step(&mut self, dt_secs: f32) -> bool {
        if self.is_settled() {
            self.value = self.target;
            self.velocity = 0.0;
            return false;
        }

        let clamped_dt = dt_secs.clamp(0.0, 0.05);
        let substeps = ((clamped_dt / 0.004).ceil() as u32).clamp(1, 16);
        let h = clamped_dt / substeps as f32;

        for _ in 0..substeps {
            let disp = self.value - self.target;
            let accel = (-self.stiffness * disp - self.damping * self.velocity) / self.mass;
            self.velocity += accel * h;
            self.value += self.velocity * h;
        }

        if (self.value - self.target).abs() < 0.0008 && self.velocity.abs() < 0.002 {
            self.value = self.target;
            self.velocity = 0.0;
            return false;
        }

        true
    }
}

/// Frame delta tracker that pauses cleanly when idle so first frame after sleep
/// uses a nominal 1/120s step rather than a huge stale delta.
pub struct FrameClock {
    last_tick: Option<Instant>,
}

impl FrameClock {
    pub fn new() -> Self {
        Self { last_tick: None }
    }

    pub fn tick(&mut self) -> f32 {
        let now = Instant::now();
        let dt = match self.last_tick {
            Some(prev) => now.duration_since(prev).as_secs_f32().min(0.033),
            None => 1.0 / 120.0,
        };
        self.last_tick = Some(now);
        dt
    }

    pub fn reset(&mut self) {
        self.last_tick = None;
    }
}
