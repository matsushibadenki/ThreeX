//! Bounded quality steps driven by completed GPU timestamp samples.
use std::time::Duration;

use crate::GpuFrameTiming;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct QualityStep(u8);

impl QualityStep {
    const MAX: u8 = 3;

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

pub(crate) struct AdaptiveQuality {
    target_ns: f64,
    step: QualityStep,
    over: u8,
    under: u8,
    cooldown: u8,
    samples: [f64; 5],
    cursor: usize,
    filled: bool,
}

impl AdaptiveQuality {
    pub fn new(target: Duration) -> Self {
        Self {
            target_ns: target.as_nanos() as f64,
            step: QualityStep::default(),
            over: 0,
            under: 0,
            cooldown: 0,
            samples: [0.; 5],
            cursor: 0,
            filled: false,
        }
    }

    pub fn step(&self) -> QualityStep {
        self.step
    }

    pub fn observe(&mut self, timing: GpuFrameTiming) {
        let ns = timing.culling_ns + timing.drawing_ns + timing.hiz_build_ns;
        if !ns.is_finite() || ns <= 0. {
            return;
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
        let mut sorted = self.samples;
        sorted.sort_unstable_by(f64::total_cmp);
        let ns = sorted[sorted.len() / 2];
        if ns > self.target_ns * 1.10 {
            self.over += 1;
            self.under = 0;
        } else if ns < self.target_ns * 0.80 {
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
        if next != self.step.0 {
            self.step = QualityStep(next);
            self.cooldown = 4;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quality_requires_sustained_load_and_recovers_gradually() {
        let mut policy = AdaptiveQuality::new(Duration::from_nanos(1000));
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
}
