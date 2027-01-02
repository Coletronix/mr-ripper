//! What a rip is asked to do, and the state the interface shows while it runs.
use crate::events::{self, Happening, Report};
use crate::film::Film;
use crate::settings::{AudioFormat, GameFormat, VideoFormat};
use mrr_core::{Album, CancelToken, Disc, Event, EventSink, LogLevel, Progress, Source, TrackVerification};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq)]
pub struct TitlePick {
    pub id: u32,
    /// Stream indices to keep.
    pub streams: Vec<u32>,
    /// Output path without its extension, relative to the output folder; a template's result, or typed in.
    pub file_stem: String,
}

#[derive(Clone, Debug, PartialEq)]
#[expect(clippy::large_enum_variant, reason = "only a handful exist at a time")]
pub enum Work {
    Video { titles: Vec<TitlePick>, format: VideoFormat },
    Audio { tracks: Vec<u8>, album: Album, format: AudioFormat },
    /// Rip a ROM game disc into a playable Windows + Linux package.
    Game { format: GameFormat, name: String },
    /// Copy the entire disc directly into a single verified `.iso` image file.
    Iso { name: String },
    /// A decrypted, playable copy of the whole disc: ISO where possible, else a folder. Named after the disc.
    Backup,
}

#[derive(Clone, Debug)]
pub struct JobSpec {
    pub source: Source,
    pub disc: Disc,
    pub work: Work,
    pub out_dir: PathBuf,
    /// What is known about the film, to be put beside it.
    pub film: Option<Box<Film>>,
}

impl JobSpec {
    pub fn title(&self) -> String {
        match &self.work {
            Work::Audio { album, .. } if !album.title.is_empty() => album.title.clone(),
            Work::Game { name, .. } | Work::Iso { name } if !name.is_empty() => name.clone(),
            _ if self.disc.name.is_empty() => self.disc.kind.label().to_owned(),
            _ => self.disc.name.clone(),
        }
    }
    pub fn summary(&self) -> String {
        let plural = |n: usize, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
        match &self.work {
            Work::Video { titles, format } => format!("{} to {}", plural(titles.len(), "title"), format.label()),
            Work::Audio { tracks, format, .. } => format!("{} to {}", plural(tracks.len(), "track"), format.label()),
            Work::Game { format, .. } => format.label().to_owned(),
            Work::Iso { .. } => "Disc ISO image".to_owned(),
            Work::Backup => "Backup of the whole disc".to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    /// Waiting for the drive or for an encoder slot.
    Waiting,
    Reading,
    /// The disc is no longer needed.
    Processing,
    Done,
    Failed(String),
    Cancelled,
}

impl Phase {
    pub fn is_over(&self) -> bool {
        matches!(self, Self::Done | Self::Failed(_) | Self::Cancelled)
    }
}

#[derive(Clone, Debug)]
pub struct JobState {
    pub phase: Phase,
    pub step: String,
    pub progress: Progress,
    /// (work finished, all work), in units that weigh a job's steps against each other.
    pub steps: (u32, u32),
    /// How many of those units the running step is worth.
    pub weight: u32,
    pub started: Option<Instant>,
    pub finished: Option<Instant>,
    pub log: VecDeque<(LogLevel, String)>,
    pub files: Vec<(PathBuf, u64)>,
    pub issues: Vec<(u64, u32, bool)>,
    pub tracks: Vec<(u8, TrackVerification)>,
    /// The last quarter of the work that was told about.
    quarter: u8,
}

impl Default for JobState {
    fn default() -> Self {
        Self {
            phase: Phase::Waiting,
            step: String::new(),
            progress: Progress::default(),
            steps: (0, 1),
            weight: 1,
            started: None,
            finished: None,
            log: VecDeque::new(),
            files: Vec::new(),
            issues: Vec::new(),
            tracks: Vec::new(),
            quarter: 0,
        }
    }
}

impl JobState {
    /// How much of the whole job is done, 0 to 1.
    pub fn fraction(&self) -> f32 {
        match self.phase {
            Phase::Done => 1.0,
            _ => ((self.steps.0 as f32 + self.weight as f32 * self.progress.fraction()) / self.steps.1.max(1) as f32).clamp(0.0, 1.0),
        }
    }
    /// Sectors that could not be read and are missing from what was made.
    pub fn lost_sectors(&self) -> u64 {
        self.issues.iter().filter(|(_, _, recovered)| !recovered).map(|(_, count, _)| u64::from(*count)).sum()
    }
    pub fn elapsed(&self) -> Duration {
        match (self.started, self.finished) {
            (Some(start), Some(end)) => end - start,
            (Some(start), None) => start.elapsed(),
            _ => Duration::ZERO,
        }
    }
    /// Time left in the running step, once its speed has settled.
    pub fn step_remaining(&self) -> Option<Duration> {
        let p = self.progress;
        (p.bytes_per_second > 1.0 && p.total > p.done && p.done * 200 > p.total)
            .then(|| Duration::from_secs_f64((p.total - p.done) as f64 / p.bytes_per_second))
    }
}

/// A queued or running rip. Clones share the same state.
#[derive(Clone)]
pub struct Job {
    pub id: u64,
    pub spec: Arc<JobSpec>,
    pub cancel: CancelToken,
    state: Arc<Mutex<JobState>>,
    wake: Arc<dyn Fn() + Send + Sync>,
    reports: Option<Report>,
}

impl Job {
    pub fn new(id: u64, spec: JobSpec, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self { id, spec: Arc::new(spec), cancel: CancelToken::new(), state: Arc::default(), wake, reports: None }
    }
    pub fn with_reports(mut self, reports: Option<Report>) -> Self {
        self.reports = reports;
        self
    }
    /// Tells whoever listens. Not to be called while the state is held.
    pub(crate) fn report(&self, what: impl FnOnce(&Self) -> Happening) {
        if let Some(reports) = &self.reports {
            reports(what(self));
        }
    }
    pub fn state(&self) -> MutexGuard<'_, JobState> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
    pub fn set_phase(&self, phase: Phase) {
        let starts = {
            let mut state = self.state();
            let starts = state.phase == Phase::Waiting && phase == Phase::Reading;
            if state.started.is_none() && phase != Phase::Waiting {
                state.started = Some(Instant::now());
            }
            if phase.is_over() {
                state.finished = Some(Instant::now());
            }
            state.phase = phase;
            starts
        };
        (self.wake)();
        if starts {
            self.report(events::started);
        }
    }
    /// The step that progress reports are about from now on is worth `weight` units.
    pub fn begin_step(&self, weight: u32) {
        let mut state = self.state();
        state.weight = weight;
        state.progress = Progress::default();
    }
    /// A step worth `weight` units is complete. It may be one that ran behind the one shown.
    pub fn step_done(&self, weight: u32, shown: bool) {
        let mut state = self.state();
        state.steps.0 = (state.steps.0 + weight).min(state.steps.1);
        if shown {
            state.progress = Progress::default();
        }
    }
}

impl EventSink for Job {
    fn send(&self, event: Event) {
        let written = if let Event::FileWritten { path, bytes } = &event { Some((path.clone(), *bytes)) } else { None };
        let quarter = {
            let mut state = self.state();
            match event {
                Event::Log { level, message } => {
                    log::debug!("job {}: {message}", self.id);
                    if state.log.len() >= 2000 {
                        state.log.pop_front();
                    }
                    state.log.push_back((level, message));
                }
                // MakeMKV announces every single file it copies.
                Event::Step { name } if name == state.step => {}
                Event::Step { name } => {
                    state.log.push_back((LogLevel::Info, name.clone()));
                    state.step = name;
                    state.progress = Progress::default();
                }
                Event::Progress(progress) => state.progress = progress,
                Event::SectorIssue { lba, count, recovered } => {
                    if state.issues.len() < 10_000 {
                        state.issues.push((lba, count, recovered));
                    }
                }
                Event::TrackVerified { track, status } => {
                    state.tracks.retain(|(number, _)| *number != track);
                    state.tracks.push((track, status));
                }
                Event::FileWritten { path, bytes } => state.files.push((path, bytes)),
            }
            let quarter = (state.fraction() * 4.0) as u8;
            let further = quarter > state.quarter && quarter < 4 && !state.phase.is_over();
            state.quarter = state.quarter.max(quarter);
            further.then_some(quarter)
        };
        (self.wake)();
        if let Some((path, bytes)) = written {
            self.report(|job| events::file_written(job, &path, bytes));
        }
        if let Some(quarter) = quarter {
            self.report(|job| events::progress(job, quarter * 25));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_spans_steps() {
        let spec = JobSpec { source: Source::Drive("x".into()), disc: Disc::default(), work: Work::Backup, out_dir: PathBuf::new(), film: None };
        let job = Job::new(1, spec, Arc::new(|| {}));
        job.state().steps = (0, 2);
        job.set_phase(Phase::Reading);
        job.send(Event::Progress(Progress { done: 1, total: 2, ..Default::default() }));
        assert_eq!(job.state().fraction(), 0.25);
        job.step_done(1, true);
        assert_eq!(job.state().fraction(), 0.5);
        job.set_phase(Phase::Done);
        assert_eq!(job.state().fraction(), 1.0);
        assert!(job.state().finished.is_some());
    }
}
