//! Bounded quality steps driven by completed GPU timestamp samples.
use std::time::{Duration, Instant};

use crate::GpuFrameTiming;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct QualityStep(u8);

impl QualityStep {
    const MAX: u8 = 3;

    pub fn interaction(level: u8) -> Self {
        Self(level)
    }

    pub fn lod_multiplier(self) -> f32 {
        [1., 1.5, 2.25, 3.375][usize::from(self.0)]
    }

    pub fn render_size(self, width: u32, height: u32) -> [u32; 2] {
        let numerator = [8, 7, 6, 4][usize::from(self.0)];
        [width, height].map(|dimension| (u64::from(dimension) * numerator / 8).max(1) as u32)
    }

    pub fn geometry_prefetch(
        self,
        base: crate::streaming::RequestBudget,
    ) -> crate::streaming::RequestBudget {
        crate::streaming::RequestBudget {
            requests: base.requests >> self.0,
            visits: base.visits >> self.0,
            bytes: base.bytes >> self.0,
        }
    }

    pub fn mip_read_limit(self, limit: u64) -> u64 {
        limit >> self.0
    }
}

struct RecoveryProbe {
    lower_ns: f64,
    samples_left: u8,
}

pub(crate) struct AdaptiveQuality {
    target_ns: f64,
    min_interval: Duration,
    changed_at: Option<Instant>,
    step: QualityStep,
    floor: QualityStep,
    over: u8,
    under: u8,
    cooldown: u8,
    samples: [f64; 5],
    cursor: usize,
    filled: bool,
    prediction: bool,
    recovery: Option<RecoveryProbe>,
    adjacent_ratios: [f64; QualityStep::MAX as usize],
}

impl AdaptiveQuality {
    pub fn new(target: Duration, min_interval: Duration) -> Self {
        Self {
            target_ns: target.as_nanos() as f64,
            min_interval,
            changed_at: None,
            step: QualityStep::default(),
            floor: QualityStep::default(),
            over: 0,
            under: 0,
            cooldown: 0,
            samples: [0.; 5],
            cursor: 0,
            filled: false,
            prediction: true,
            recovery: None,
            adjacent_ratios: [1.; QualityStep::MAX as usize],
        }
    }

    pub fn step(&self) -> QualityStep {
        self.step
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn set_floor(&mut self, floor: QualityStep) {
        if self.floor == floor {
            return;
        }
        self.step = if self.step == self.floor {
            floor
        } else {
            self.step.max(floor)
        };
        self.floor = floor;
        self.over = 0;
        self.under = 0;
        self.cooldown = 0;
        self.cursor = 0;
        self.filled = false;
        self.changed_at = None;
        self.set_prediction(self.prediction);
    }

    pub fn set_prediction(&mut self, enabled: bool) {
        self.prediction = enabled;
        self.recovery = None;
        self.adjacent_ratios.fill(1.);
    }

    pub fn observe(&mut self, timing: GpuFrameTiming) {
        let ns = timing.culling_ns + timing.drawing_ns + timing.hiz_build_ns;
        if !ns.is_finite() || ns <= 0. {
            return;
        }
        if let Some(probe) = &mut self.recovery {
            probe.samples_left -= 1;
            if probe.samples_left == 0 {
                self.recovery = None;
            }
        }
        self.samples[self.cursor] = ns;
        self.cursor = (self.cursor + 1) % self.samples.len();
        self.filled |= self.cursor == 0;
        if !self.filled {
            return;
        }
        if self.cooldown > 0 {
            self.cooldown -= 1;
            return;
        }
        if self
            .changed_at
            .is_some_and(|at| at.elapsed() < self.min_interval)
        {
            return;
        }
        let mut sorted = self.samples;
        sorted.sort_unstable_by(f64::total_cmp);
        let ns = sorted[sorted.len() / 2];
        let step = self.step.0;
        let can_recover = self.step > self.floor
            && (!self.prediction
                || ns * self.adjacent_ratios[usize::from(step - 1)] <= self.target_ns);
        if ns > self.target_ns * 1.10 {
            self.over += 1;
            self.under = 0;
        } else if ns < self.target_ns * 0.80 && can_recover {
            self.under += 1;
            self.over = 0;
        } else {
            self.over = 0;
            self.under = 0;
        }
        let next = if self.over == 5 {
            (self.step.0 + 1).min(QualityStep::MAX)
        } else if self.under == 8 {
            self.step.0.saturating_sub(1)
        } else {
            return;
        };
        self.over = 0;
        self.under = 0;
        if next != step {
            if self.prediction {
                if next < step {
                    self.recovery = Some(RecoveryProbe {
                        lower_ns: ns,
                        samples_left: 48,
                    });
                } else if let Some(probe) = self.recovery.take() {
                    // The recent upgrade was rejected by sustained overload.
                    // Retain the adjacent cost increase relative to the cheaper tier
                    // so a genuinely lighter scene can still recover.
                    self.adjacent_ratios[usize::from(step)] = (ns / probe.lower_ns).clamp(1., 4.);
                }
            }
            self.step = QualityStep(next);
            self.cooldown = 4;
            self.changed_at = (!self.min_interval.is_zero()).then(Instant::now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quality_requires_sustained_load_and_recovers_gradually() {
        let mut policy = AdaptiveQuality::new(Duration::from_nanos(1000), Duration::ZERO);
        let sample = |ns| GpuFrameTiming {
            culling_ns: ns,
            drawing_ns: 10.,
            hiz_build_ns: 0.,
        };
        for ns in [1200., 700., 900., 1050.].into_iter().cycle().take(100) {
            policy.observe(sample(ns));
            assert_eq!(policy.step(), QualityStep(0));
        }
        for _ in 0..7 {
            policy.observe(sample(1200.));
        }
        assert_eq!(policy.step(), QualityStep(1));
        assert_eq!(policy.step().mip_read_limit(u64::MAX), u64::MAX / 2);
        for _ in 0..11 {
            policy.observe(sample(700.));
        }
        assert_eq!(policy.step(), QualityStep(1));
        policy.observe(sample(f64::NAN));
        policy.observe(sample(700.));
        assert_eq!(policy.step(), QualityStep(0));
        // A successful recovery has settled before a separate load increase.
        for _ in 0..48 {
            policy.observe(sample(700.));
        }
        for _ in 0..100 {
            policy.observe(sample(1200.));
        }
        assert_eq!(policy.step(), QualityStep(3));
        assert_eq!(policy.step().mip_read_limit(1024), 128);
        for _ in 0..100 {
            policy.observe(sample(700.));
        }
        assert_eq!(policy.step(), QualityStep(0));
    }

    #[test]
    fn failed_upgrade_predicts_adjacent_cost_until_workload_drops() {
        for prediction in [false, true] {
            let mut quality = AdaptiveQuality::new(Duration::from_nanos(1000), Duration::ZERO);
            quality.set_prediction(prediction);
            let mut changes = 0;
            for _ in 0..120 {
                let before = quality.step();
                let drawing_ns = if before == QualityStep(0) {
                    1200.
                } else {
                    750.
                };
                quality.observe(GpuFrameTiming {
                    drawing_ns,
                    culling_ns: 0.,
                    hiz_build_ns: 0.,
                });
                changes += usize::from(quality.step() != before);
            }
            if prediction {
                assert_eq!(changes, 3);
                assert_eq!(quality.step(), QualityStep(1));
                for _ in 0..12 {
                    quality.observe(GpuFrameTiming {
                        drawing_ns: 500.,
                        culling_ns: 0.,
                        hiz_build_ns: 0.,
                    });
                }
                assert_eq!(quality.step(), QualityStep(0));
            } else {
                assert!(changes > 3);
            }
        }
    }

    #[test]
    fn adaptive_steps_respect_the_power_floor() {
        let mut quality = AdaptiveQuality::new(Duration::from_nanos(1000), Duration::ZERO);
        quality.set_floor(QualityStep(2));
        let sample = |drawing_ns| GpuFrameTiming {
            drawing_ns,
            culling_ns: 0.,
            hiz_build_ns: 0.,
        };
        for _ in 0..32 {
            quality.observe(sample(500.));
        }
        assert_eq!(quality.step(), QualityStep(2));
        for _ in 0..32 {
            quality.observe(sample(1200.));
        }
        assert_eq!(quality.step(), QualityStep(3));
        for _ in 0..32 {
            quality.observe(sample(500.));
        }
        assert_eq!(quality.step(), QualityStep(2));
        quality.set_floor(QualityStep(0));
        assert_eq!(quality.step(), QualityStep(0));
    }
}
