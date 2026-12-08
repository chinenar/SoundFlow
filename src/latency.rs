//! Adaptive capture-to-render scheduling. No hardware latency claims.
use serde::{Deserialize, Serialize};
use std::time::Duration;
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    UltraLow,
    #[default]
    Balanced,
    Stable,
}
impl Mode {
    pub const ALL: [Self; 3] = [Self::UltraLow, Self::Balanced, Self::Stable];
    pub fn label(self) -> &'static str {
        match self {
            Self::UltraLow => "Ultra Low",
            Self::Balanced => "Balanced",
            Self::Stable => "Stable",
        }
    }
    fn guard(self) -> Duration {
        Duration::from_millis(match self {
            Self::UltraLow => 2,
            Self::Balanced => 5,
            Self::Stable => 12,
        })
    }
    fn hold(self) -> Duration {
        Duration::from_secs(match self {
            Self::UltraLow => 2,
            Self::Balanced => 4,
            Self::Stable => 8,
        })
    }
}
/// Estimate the required lead from the last available captured sample, in
/// the SAME device-clock timeline used by the renderer. Do not chase an
/// absent microphone or an indefinitely stalled driver with growing delay.
pub struct Adaptive {
    mode: Mode,
    minimum: Duration,
    ceiling: Duration,
    last_capture: Duration,
    last_change: Duration,
    last_window: Duration,
    peak_need: Duration,
    guard_extra: Duration,
    initialized: bool,
}
impl Adaptive {
    pub fn new(mode: Mode) -> Self {
        Self {
            mode,
            minimum: Duration::ZERO,
            ceiling: Duration::ZERO,
            last_capture: Duration::ZERO,
            last_change: Duration::ZERO,
            last_window: Duration::ZERO,
            peak_need: Duration::ZERO,
            guard_extra: Duration::ZERO,
            initialized: false,
        }
    }
    #[cfg(test)]
    pub fn minimum(&self) -> Duration {
        self.minimum
    }
    pub fn update(
        &mut self,
        start: Duration,
        end: Duration,
        first: Duration,
        latest: Duration,
        missing: bool,
    ) -> Duration {
        let base_need = end.saturating_sub(latest);
        let guard = self.mode.guard();
        if !self.initialized {
            self.initialized = true;
            self.minimum = (base_need + guard).max(start.saturating_sub(first));
            self.ceiling = self.minimum + Duration::from_millis(80);
            self.last_change = start;
            self.last_window = start;
            self.last_capture = latest;
            self.peak_need = base_need;
            return self.minimum;
        }
        // Capture has not advanced: this is a missing packet/stall, not a
        // higher latency requirement. The existing watchdog handles it.
        if latest <= self.last_capture {
            return self.minimum;
        }
        self.last_capture = latest;
        self.peak_need = self.peak_need.max(base_need.min(self.ceiling));
        if missing && start.saturating_sub(self.last_change) >= Duration::from_millis(100) {
            self.guard_extra =
                (self.guard_extra + Duration::from_millis(2)).min(Duration::from_millis(24));
            self.minimum = (self.minimum + Duration::from_millis(3))
                .max(base_need + guard + self.guard_extra)
                .min(self.ceiling);
            self.last_change = start;
        } else if base_need + guard > self.minimum + Duration::from_millis(1) {
            self.minimum = (base_need + guard + self.guard_extra).min(self.ceiling);
            self.last_change = start;
        }
        if start.saturating_sub(self.last_window) >= self.mode.hold() {
            let desired = (self.peak_need + guard + self.guard_extra).min(self.ceiling);
            if start.saturating_sub(self.last_change) >= self.mode.hold() {
                if self.minimum > desired {
                    self.minimum = self
                        .minimum
                        .saturating_sub(Duration::from_millis(1))
                        .max(desired);
                }
                self.guard_extra = self.guard_extra.saturating_sub(Duration::from_millis(1));
            }
            self.peak_need = base_need;
            self.last_window = start;
        }
        self.minimum
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }
    #[test]
    fn profiles_and_startup() {
        for (mode, guard) in [(Mode::UltraLow, 2), (Mode::Balanced, 5), (Mode::Stable, 12)] {
            let mut a = Adaptive::new(mode);
            assert_eq!(
                a.update(ms(20), ms(30), ms(15), ms(20), false),
                ms(10 + guard)
            );
        }
    }
    #[test]
    fn stalls_do_not_grow_buffer_and_recovering_stream_can_grow() {
        let mut a = Adaptive::new(Mode::Balanced);
        let initial = a.update(ms(20), ms(30), ms(15), ms(20), false);
        for t in 1..100 {
            assert_eq!(
                a.update(ms(30 + t * 10), ms(40 + t * 10), ms(15), ms(20), true),
                initial
            );
        }
        assert!(a.update(ms(1200), ms(1210), ms(15), ms(1180), true) > initial);
    }
    #[test]
    fn stable_windows_reduce_excess_lead_gradually() {
        let mut a = Adaptive::new(Mode::UltraLow);
        let initial = a.update(ms(100), ms(110), ms(10), ms(100), false);
        for t in 1..=1000 {
            let now = 100 + t * 10;
            a.update(ms(now), ms(now + 10), ms(10), ms(now), false);
        }
        assert!(a.minimum() < initial);
        assert!(a.minimum() >= ms(12));
    }
    #[test]
    fn old_preferences_default_balanced() {
        #[derive(Deserialize)]
        struct P {
            #[serde(default)]
            mode: Mode,
        }
        assert_eq!(toml::from_str::<P>("").unwrap().mode, Mode::Balanced);
    }
}
