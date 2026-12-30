//! Scanning a source, and running a rip job: what ties the backends together.
mod audio;
mod backup;
mod game;
mod open;
mod scan;
mod video;

pub use scan::scan;

use crate::events;
use crate::job::{Job, Phase, Work};
use crate::queue::{Resources, SlotGuard, Slots};
use crate::settings::Settings;
use crate::tools::Tools;
use mrr_core::{Album, Disc, Error, EventSink, Progress, Result, Source, Toc};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

#[derive(Clone, Debug, Default)]
pub struct Scan {
    pub disc: Disc,
    /// Album candidates for an audio CD, best first.
    pub albums: Vec<Album>,
    pub toc: Option<Toc>,
}

/// Runs a job to its end. The queue calls this on a thread of its own.
pub fn run(job: &Job, settings: &Settings, tools: &Tools, resources: &Resources) -> Result<()> {
    std::fs::create_dir_all(&job.spec.out_dir)
        .map_err(|e| Error::other(format!("{} cannot be written to: {e}", job.spec.out_dir.display())))?;
    let context = Context { job, settings, tools, resources };
    match &job.spec.work {
        Work::Video { titles, format } => video::run(&context, titles, *format),
        Work::Audio { tracks, album, format } => audio::run(&context, tracks, album, *format),
        Work::Game { format, name } => game::run(&context, *format, name),
        Work::Iso { name } => backup::run_iso(&context, name),
        Work::Backup => backup::run(&context),
    }
}

struct Context<'a> {
    job: &'a Job,
    settings: &'a Settings,
    tools: &'a Tools,
    resources: &'a Resources,
}

impl Context<'_> {
    fn source(&self) -> &Source {
        &self.job.spec.source
    }
    fn reader(&self) -> Arc<Slots> {
        self.resources.reader(self.source())
    }
    /// Give the drive back without ejecting yet, while post-processing writes the final files. Returns what tells
    /// this disc apart, so that the tray is opened later only if it still holds the same one.
    fn release_reader(&self, slot: SlotGuard<'_>) -> Option<(u64, u64)> {
        let disc = match self.source() {
            Source::Drive(path) if self.settings.eject_when_done => crate::watch::disc_identity(path),
            _ => None,
        };
        let wanted = self.reader().is_wanted();
        drop(slot);
        self.job.set_phase(Phase::Processing);
        self.tell_free(wanted);
        disc
    }
    /// Open the tray once all output files are written, when the user wants that, no other job is reading or
    /// waiting on the disc, and the disc is still the one this job read: another may have gone in meanwhile.
    fn eject_if_wanted(&self, disc: Option<(u64, u64)>) {
        let Some(disc) = disc.filter(|_| self.settings.eject_when_done) else { return };
        let reader = self.reader();
        if let Some(_slot) = reader.try_acquire()
            && !reader.is_wanted()
            && let Source::Drive(path) = self.source()
            && crate::watch::disc_identity(path) == Some(disc)
            && let Err(error) = crate::watch::set_tray(path, true)
        {
            self.job.warn(&format!("The disc was not ejected: {error}"));
        }
    }
    /// Give the drive back, and open its tray when the user wants that and no other job needs the disc.
    fn release(&self, slot: SlotGuard<'_>) {
        let wanted = self.reader().is_wanted();
        if self.settings.eject_when_done
            && !wanted
            && let Source::Drive(path) = self.source()
            && let Err(error) = crate::watch::set_tray(path, true)
        {
            self.job.warn(&format!("The disc was not ejected: {error}"));
        }
        drop(slot);
        self.job.set_phase(Phase::Processing);
        self.tell_free(wanted);
    }
    fn tell_free(&self, wanted: bool) {
        if !wanted && matches!(self.source(), Source::Drive(_)) {
            self.job.report(events::disc_free);
        }
    }
    fn need_space(&self, bytes: u64) -> Result<()> {
        match crate::space::free(&self.job.spec.out_dir) {
            Some(free) if free < bytes => Err(Error::NoSpace(format!(
                "not enough space in {}: about {:.1} GB is needed and {:.1} GB is free",
                self.job.spec.out_dir.display(),
                bytes as f64 / 1e9,
                free as f64 / 1e9
            ))),
            _ => Ok(()),
        }
    }
}

/// A folder for unfinished work, beside the output so that finishing is a rename. Deleted when dropped.
struct WorkDir(PathBuf);

impl WorkDir {
    fn new(out_dir: &Path, job: u64) -> Result<Self> {
        let path = out_dir.join(format!(".mr-ripper-{}-{job}", std::process::id()));
        std::fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
    fn file(&self, name: impl AsRef<Path>) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            log::warn!("{} was left behind: {error}", self.0.display());
        }
    }
}

/// Makes the folder for a file, and takes it away again if nothing ended up in it.
struct Folder(Option<PathBuf>);

impl Folder {
    fn of(file: &Path) -> Result<Self> {
        let Some(parent) = file.parent().filter(|p| !p.exists()) else { return Ok(Self(None)) };
        std::fs::create_dir_all(parent)?;
        Ok(Self(Some(parent.to_owned())))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        // Only an empty folder can be removed this way.
        if let Some(path) = &self.0 {
            std::fs::remove_dir(path).ok();
        }
    }
}

/// Moves a finished file to its final name without replacing anything. Returns the name it got.
fn finish_file(from: &Path, to: &Path) -> Result<PathBuf> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let to = crate::naming::unique_path(to);
    std::fs::rename(from, &to)?;
    Ok(to)
}

/// A speed that follows the last few seconds.
struct Meter {
    last: Option<(Instant, u64)>,
    speed: f64,
}

impl Meter {
    fn new() -> Self {
        Self { last: None, speed: 0.0 }
    }
    /// `None` until enough time has passed since the last report.
    fn tick(&mut self, done: u64, total: u64, lba: Option<u64>) -> Option<Progress> {
        let now = Instant::now();
        match self.last {
            Some((then, before)) => {
                let seconds = (now - then).as_secs_f64();
                if seconds < 0.25 && done < total {
                    return None;
                }
                let speed = done.saturating_sub(before) as f64 / seconds.max(0.001);
                let weight = if self.speed == 0.0 { 1.0 } else { (seconds / 4.0).min(1.0) };
                self.speed += (speed - self.speed) * weight;
                self.last = Some((now, done));
            }
            None => self.last = Some((now, done)),
        }
        Some(Progress { done, total, bytes_per_second: self.speed, lba })
    }
}
