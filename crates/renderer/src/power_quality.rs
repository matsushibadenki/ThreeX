//! Native power and sustained-workload policies. Sampling never schedules frames.
use std::time::{Duration, Instant};

use crate::adaptive_quality::QualityStep;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum QualityProfile {
    #[default]
    Standard,
    Battery,
    LowPower,
    SustainedLoad,
}

impl QualityProfile {
    pub(crate) fn floor(self) -> u8 {
        match self {
            Self::Standard => 0,
            Self::Battery => 1,
            Self::LowPower => 2,
            Self::SustainedLoad => 3,
        }
    }
    pub(crate) fn resolution_step(self, step: QualityStep) -> QualityStep {
        match self {
            // The small step rarely pays for a separate presentation pass.
            Self::Battery if step == QualityStep::interaction(1) => QualityStep::default(),
            Self::LowPower => QualityStep::interaction(3),
            _ => step,
        }
    }
}

const REFRESH: Duration = Duration::from_secs(2);
const IDLE_RESET: Duration = Duration::from_secs(10);
const LOAD_TRIGGER: Duration = Duration::from_secs(30);
const SAMPLE_GAP: Duration = Duration::from_millis(500);
const BUSY_GPU_NS: f64 = 8_000_000.;

#[derive(Default)]
pub(crate) struct PowerQuality {
    system: QualityProfile,
    override_profile: Option<QualityProfile>,
    refreshed: Option<Instant>,
    last_frame: Option<Instant>,
    sample: Option<(Instant, bool)>,
    busy_time: Duration,
    sustained: bool,
}

impl PowerQuality {
    pub fn set_override(&mut self, profile: Option<QualityProfile>) {
        self.override_profile = profile;
        self.refreshed = None;
        self.sample = None;
        self.busy_time = Duration::ZERO;
        self.sustained = false;
    }

    pub fn profile(&self) -> QualityProfile {
        self.override_profile.unwrap_or(if self.sustained {
            QualityProfile::SustainedLoad
        } else {
            self.system
        })
    }

    pub fn begin_frame(&mut self, now: Instant) {
        if self
            .last_frame
            .is_some_and(|last| now.duration_since(last) >= IDLE_RESET)
        {
            self.sample = None;
            self.busy_time = Duration::ZERO;
            self.sustained = false;
        }
        self.last_frame = Some(now);
        if self.override_profile.is_none()
            && self
                .refreshed
                .is_none_or(|last| now.duration_since(last) >= REFRESH)
        {
            self.system = system_profile();
            self.refreshed = Some(now);
        }
    }

    pub fn observe(&mut self, now: Instant, gpu_ns: f64) {
        if self.override_profile.is_some() || self.sustained || !gpu_ns.is_finite() || gpu_ns <= 0.
        {
            return;
        }
        let busy = gpu_ns >= BUSY_GPU_NS;
        if let Some((last, previously_busy)) = self.sample.replace((now, busy)) {
            let gap = now.duration_since(last);
            if gap > SAMPLE_GAP {
                self.busy_time = Duration::ZERO;
            } else if busy && previously_busy {
                self.busy_time += gap;
                self.sustained = self.busy_time >= LOAD_TRIGGER;
            } else {
                self.busy_time = self.busy_time.saturating_sub(2 * gap);
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn system_profile() -> QualityProfile {
    use core_foundation::{
        base::{CFType, CFTypeRef, TCFType},
        string::{CFString, CFStringRef},
    };
    use objc2_foundation::{NSProcessInfo, NSProcessInfoThermalState};
    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOPSCopyPowerSourcesInfo() -> CFTypeRef;
        fn IOPSGetProvidingPowerSourceType(snapshot: CFTypeRef) -> CFStringRef;
    }
    objc2::rc::autoreleasepool(|_| {
        let info = NSProcessInfo::processInfo();
        if objc2::available!(macos = 10.15)
            && matches!(
                info.thermalState(),
                NSProcessInfoThermalState::Serious | NSProcessInfoThermalState::Critical
            )
        {
            return QualityProfile::SustainedLoad;
        }
        if objc2::available!(macos = 12.0) && info.isLowPowerModeEnabled() {
            return QualityProfile::LowPower;
        }
        // IOKit returns an owned snapshot and a borrowed CFString tied to it.
        let battery = unsafe {
            let snapshot = IOPSCopyPowerSourcesInfo();
            if snapshot.is_null() {
                false
            } else {
                let snapshot = CFType::wrap_under_create_rule(snapshot);
                let source = IOPSGetProvidingPowerSourceType(snapshot.as_CFTypeRef());
                !source.is_null()
                    && CFString::wrap_under_get_rule(source) == CFString::new("Battery Power")
            }
        };
        if battery {
            QualityProfile::Battery
        } else {
            QualityProfile::Standard
        }
    })
}

#[cfg(not(target_os = "macos"))]
fn system_profile() -> QualityProfile {
    QualityProfile::Standard
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sustained_load_latches_until_idle_and_profiles_can_be_overridden() {
        let mut policy = PowerQuality::default();
        let start = Instant::now();
        for tick in 0..=120 {
            policy.observe(start + Duration::from_millis(250 * tick), BUSY_GPU_NS);
            if tick < 120 {
                assert_eq!(policy.profile(), QualityProfile::Standard);
            }
        }
        assert_eq!(policy.profile(), QualityProfile::SustainedLoad);
        let last = start + LOAD_TRIGGER;
        policy.last_frame = Some(last);
        policy.observe(last + Duration::from_millis(50), 1.);
        assert_eq!(policy.profile(), QualityProfile::SustainedLoad);
        policy.begin_frame(last + IDLE_RESET);
        assert!(!policy.sustained);

        policy.set_override(Some(QualityProfile::LowPower));
        assert_eq!(policy.profile().floor(), 2);
        policy.set_override(Some(QualityProfile::Battery));
        assert_eq!(policy.profile().floor(), 1);
    }

    #[test]
    fn sporadic_samples_do_not_count_as_sustained_load() {
        let mut policy = PowerQuality::default();
        let start = Instant::now();
        for tick in 0..60 {
            policy.observe(start + Duration::from_secs(tick), BUSY_GPU_NS * 2.);
        }
        assert_eq!(policy.profile(), QualityProfile::Standard);
    }
}
