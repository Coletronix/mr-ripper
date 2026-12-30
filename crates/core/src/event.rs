use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LogLevel {
    Debug,
    Info,
    Warning,
    Error,
}

/// Progress of the running step. `done`/`total` share a unit (bytes, or sectors for a CD).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
    /// Source bytes per second, smoothed.
    pub bytes_per_second: f64,
    /// Absolute disc sector being read, when known: drives the disc surface map.
    pub lba: Option<u64>,
}

impl Progress {
    pub fn fraction(&self) -> f32 {
        if self.total == 0 { 0.0 } else { (self.done as f64 / self.total as f64).clamp(0.0, 1.0) as f32 }
    }
}

/// Time-normalized exponential moving average for transfer speed (bytes per second).
///
/// Uses `alpha = 1 - exp(-dt / tau)` over per-interval byte deltas rather than cumulative averages
/// since job start, so reported read/write speeds react cleanly to CAV speed ramps, layer breaks,
/// and bad-sector stalls regardless of tick cadence.
#[derive(Clone, Copy, Debug)]
pub struct SpeedEma {
    tau_secs: f64,
    bytes_per_second: f64,
    initialized: bool,
}

impl Default for SpeedEma {
    fn default() -> Self {
        // 0.75 s time constant: ~50% response in 0.5 s, ~95% in 2.2 s.
        Self::new(0.75)
    }
}

impl SpeedEma {
    pub const fn new(tau_secs: f64) -> Self {
        Self { tau_secs, bytes_per_second: 0.0, initialized: false }
    }

    pub const fn bytes_per_second(&self) -> f64 {
        self.bytes_per_second
    }

    /// Feed `delta_bytes` transferred over `elapsed` and return the updated smoothed rate.
    pub fn update(&mut self, delta_bytes: u64, elapsed: std::time::Duration) -> f64 {
        let dt = elapsed.as_secs_f64();
        if dt <= 1e-6 {
            return self.bytes_per_second;
        }
        let inst = delta_bytes as f64 / dt;
        if !self.initialized {
            if delta_bytes > 0 {
                self.bytes_per_second = inst;
                self.initialized = true;
            }
        } else {
            let tau = self.tau_secs.max(1e-3);
            let alpha = 1.0 - (-dt / tau).exp();
            self.bytes_per_second += (inst - self.bytes_per_second) * alpha;
        }
        self.bytes_per_second
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Event {
    Log { level: LogLevel, message: String },
    /// A new named step began ("Reading title 3", "Verifying track 5").
    Step { name: String },
    Progress(Progress),
    /// Sectors that needed re-reads, or stayed unreadable: marks for the disc surface map.
    SectorIssue { lba: u64, count: u32, recovered: bool },
    /// A CD track finished.
    TrackVerified { track: u8, status: crate::TrackVerification },
    /// An output file is complete.
    FileWritten { path: std::path::PathBuf, bytes: u64 },
}

/// Where a backend reports. Implementations must be cheap and must never block for long.
pub trait EventSink: Send + Sync {
    fn send(&self, event: Event);

    fn info(&self, message: &str) {
        self.send(Event::Log { level: LogLevel::Info, message: message.to_owned() });
    }
    fn warn(&self, message: &str) {
        self.send(Event::Log { level: LogLevel::Warning, message: message.to_owned() });
    }
}

pub struct NullSink;
impl EventSink for NullSink {
    fn send(&self, _: Event) {}
}

impl<F: Fn(Event) + Send + Sync> EventSink for F {
    fn send(&self, event: Event) {
        self(event)
    }
}

#[cfg(test)]
mod tests {
    use super::SpeedEma;
    use std::time::Duration;

    #[test]
    fn speed_ema_responds_quickly_and_is_cadence_invariant() {
        let mut fast_ticks = SpeedEma::default();
        let mut slow_ticks = SpeedEma::default();

        // Seed both at 4 MB/s.
        fast_ticks.update(500_000, Duration::from_millis(125));
        slow_ticks.update(2_000_000, Duration::from_millis(500));
        assert!((fast_ticks.bytes_per_second() - 4_000_000.0).abs() < 1.0);
        assert!((slow_ticks.bytes_per_second() - 4_000_000.0).abs() < 1.0);

        // Step up to 12 MB/s for 1.5 seconds: 12x 125ms ticks vs 3x 500ms ticks should match closely.
        for _ in 0..12 {
            fast_ticks.update(1_500_000, Duration::from_millis(125));
        }
        for _ in 0..3 {
            slow_ticks.update(6_000_000, Duration::from_millis(500));
        }
        assert!(fast_ticks.bytes_per_second() > 10_800_000.0, "expected rapid convergence, got {}", fast_ticks.bytes_per_second());
        assert!((fast_ticks.bytes_per_second() - slow_ticks.bytes_per_second()).abs() < 1.0);

        // A 2-second stall should decay rapidly toward 0 MB/s.
        let stalled = fast_ticks.update(0, Duration::from_secs(2));
        assert!(stalled < 1_000_000.0, "expected stall decay, got {stalled}");
    }
}
