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
