//! Scanning a source, and running a rip job: what ties the backends together.
mod audio;
mod backup;
mod game;
mod open;
mod scan;
mod video;

pub use scan::scan;

use crate::events;
use crate::job::{Job, JobSpec, Phase, Work};
use crate::queue::{Resources, SlotGuard, Slots};
use crate::settings::Settings;
use crate::tools::Tools;
use mrr_core::{Album, Disc, DiscKind, Error, EventSink, Progress, Result, SectorReader, Source, SpeedEma, Toc};
use std::fs::File;
use std::io::{ErrorKind, Write};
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
    // First, because it can be the space this rip needs.
    let left = tidy(&job.spec.out_dir);
    if left > 0 {
        job.info(&format!("Deleted {} of unfinished files from a rip that was interrupted", events::size(left)));
    }
    let context = Context { job, settings, tools, resources };
    let result = match &job.spec.work {
        Work::Video { titles, format } => video::run(&context, titles, *format),
        Work::Audio { tracks, album, format } => audio::run(&context, tracks, album, *format),
        Work::Game { format, name } => game::run(&context, *format, name),
        Work::Iso { name } => backup::run_iso(&context, name),
        Work::Backup => backup::run(&context),
    };
    result.map_err(|error| explain(error, &job.spec))
}

/// Fails when a disc of this size cannot be the one that was scanned.
fn expect_size(disc: &Disc, sectors: u64) -> Result<()> {
    // Where the drive did not tell the size, it was worked out from the titles and says nothing here.
    let unit = if disc.kind == DiscKind::AudioCd { mrr_core::CD_SECTOR } else { mrr_core::SECTOR };
    let told = disc.sectors > 0 && disc.bytes == disc.sectors * unit as u64;
    if told && sectors > 0 && sectors != disc.sectors {
        return Err(Error::other("There is another disc in the drive than when this rip was started. Put the right one in and rip it again."));
    }
    Ok(())
}

/// Says what happened, where the error itself only says what the system did.
fn explain(error: Error, spec: &JobSpec) -> Error {
    match error {
        Error::NoDisc => Error::other(match &spec.source {
            Source::Drive(_) => "The disc came out of the drive, or the drive stopped answering, before everything was read. Put the disc back in and rip it again.".to_owned(),
            Source::Iso(path) | Source::Folder(path) => format!("{} could no longer be read. Is the drive or network share it is on still there?", path.display()),
        }),
        Error::Io(error) if matches!(error.kind(), ErrorKind::StorageFull | ErrorKind::QuotaExceeded) => {
            Error::NoSpace(format!("There was no space left in {} before the rip was done", spec.out_dir.display()))
        }
        other => other,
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
    /// To be called once the drive is this job's: a job that waited may find another disc in it, and would give that the
    /// old one's names.
    fn same_disc(&self) -> Result<()> {
        let Source::Drive(path) = self.source() else { return Ok(()) };
        // An audio CD's table of contents is compared when it is read.
        if self.job.spec.disc.kind == DiscKind::AudioCd {
            return Ok(());
        }
        expect_size(&self.job.spec.disc, mrr_device::Drive::open(path)?.sector_count())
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
struct WorkDir {
    path: PathBuf,
    /// Locked for as long as the work goes on; the system lets go of it however the program ends.
    owner: Option<File>,
}

/// How the names of these folders begin, and the file in each that says whose it is.
const WORK: &str = ".mr-ripper-";
const OWNER: &str = "owner";

impl WorkDir {
    fn new(out_dir: &Path, job: u64) -> Result<Self> {
        let name = |n: u32| out_dir.join(format!("{WORK}{}-{job}-{n}", std::process::id()));
        // One may be left from another day when a program had the same number.
        let path = (1..1000).map(name).find_map(|path| match std::fs::create_dir(&path) {
            Ok(()) => Some(Ok(path)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => None,
            Err(error) => Some(Err(error)),
        });
        let path = path
            .unwrap_or_else(|| Err(ErrorKind::AlreadyExists.into()))
            .map_err(|e| Error::other(format!("{} cannot be written to: {e}", out_dir.display())))?;
        let mut owner = File::create(path.join(OWNER)).ok().filter(|file| file.try_lock().is_ok());
        // Only what has this name in it is ever tidied up, so without a lock there is none.
        if let Some(file) = &mut owner {
            file.write_all(crate::events::computer().as_bytes()).and_then(|()| file.flush()).ok();
        }
        Ok(Self { path, owner })
    }
    fn file(&self, name: impl AsRef<Path>) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        // Windows deletes no open files.
        self.owner = None;
        if let Err(error) = std::fs::remove_dir_all(&self.path) {
            log::warn!("{} was left behind: {error}", self.path.display());
        }
    }
}

/// Deletes the unfinished work of rips that ended with the program or the computer. Only what this computer made and
/// nobody works on: the folder may be on a share that others rip to as well. Returns how many bytes that was.
fn tidy(out_dir: &Path) -> u64 {
    let computer = crate::events::computer();
    let mut bytes = 0;
    for entry in std::fs::read_dir(out_dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let ours = entry.file_name().to_string_lossy().starts_with(WORK) && entry.file_type().is_ok_and(|kind| kind.is_dir());
        if !ours || computer.is_empty() || std::fs::read_to_string(path.join(OWNER)).ok().as_ref() != Some(&computer) {
            continue;
        }
        let Ok(owner) = File::options().write(true).open(path.join(OWNER)) else { continue };
        if owner.try_lock().is_err() {
            continue;
        }
        drop(owner);
        let size = folder_size(&path);
        match std::fs::remove_dir_all(&path) {
            Ok(()) => bytes += size,
            Err(error) => log::warn!("{} was left behind: {error}", path.display()),
        }
    }
    bytes
}

fn folder_size(path: &Path) -> u64 {
    let size = |entry: std::fs::DirEntry| match entry.metadata() {
        Ok(meta) if meta.is_dir() => folder_size(&entry.path()),
        Ok(meta) => meta.len(),
        Err(_) => 0,
    };
    std::fs::read_dir(path).into_iter().flatten().flatten().map(size).sum()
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
    // A full disk or a lost share may only show now, and the file must not get its name then.
    // Opened for writing, as Windows flushes nothing else; where that is not allowed, the file is whole all the same.
    match File::options().write(true).open(from).and_then(|file| file.sync_all()) {
        Err(error) if !matches!(error.kind(), ErrorKind::Unsupported | ErrorKind::InvalidInput | ErrorKind::PermissionDenied) => return Err(error.into()),
        _ => {}
    }
    let to = crate::naming::place(from, to)?;
    if let Some(parent) = to.parent() {
        crate::game::sync_dir(parent);
    }
    Ok(to)
}

/// A responsive time-normalized speed meter for backups, ISO copies, and MakeMKV reads.
struct Meter {
    last: Option<(Instant, u64)>,
    speed: SpeedEma,
}

impl Meter {
    fn new() -> Self {
        Self { last: None, speed: SpeedEma::default() }
    }
    /// `None` until enough time has passed since the last report.
    fn tick(&mut self, done: u64, total: u64, lba: Option<u64>) -> Option<Progress> {
        let now = Instant::now();
        match self.last {
            Some((then, before)) => {
                let dt = now.saturating_duration_since(then);
                if dt.as_secs_f64() < 0.25 && done < total {
                    return None;
                }
                let delta = done.saturating_sub(before);
                self.speed.update(delta, dt);
                self.last = Some((now, done));
            }
            None => self.last = Some((now, done)),
        }
        Some(Progress { done, total, bytes_per_second: self.speed.bytes_per_second(), lba })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_disc_is_noticed() {
        let disc = Disc { sectors: 1000, bytes: 1000 * 2048, ..Default::default() };
        assert!(expect_size(&disc, 1000).is_ok());
        assert!(expect_size(&disc, 1001).is_err());
        assert!(expect_size(&disc, 0).is_ok(), "the drive does not say");
        assert!(expect_size(&Disc { bytes: 5, ..disc.clone() }, 1001).is_ok(), "only a guess");
        let cd = Disc { kind: DiscKind::AudioCd, bytes: 1000 * 2352, ..disc };
        assert!(expect_size(&cd, 1001).is_err());
    }

    #[test]
    fn a_finished_file_gets_its_name_even_when_it_is_read_only() {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("part"), dir.path().join("Film/Film.mkv"));
        std::fs::write(&from, "film").unwrap();
        let mut rights = std::fs::metadata(&from).unwrap().permissions();
        rights.set_readonly(true);
        std::fs::set_permissions(&from, rights).unwrap();
        assert_eq!(finish_file(&from, &to).unwrap(), to);
        assert_eq!(std::fs::read(&to).unwrap(), b"film");
    }

    #[test]
    fn only_our_own_abandoned_work_is_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let running = WorkDir::new(dir.path(), 1).unwrap();
        std::fs::write(running.file("half.mkv"), [0; 100]).unwrap();
        let old = |name: &str, owner: Option<&str>| {
            let path = dir.path().join(name);
            std::fs::create_dir(&path).unwrap();
            std::fs::write(path.join("half.mkv"), [0; 100]).unwrap();
            owner.into_iter().for_each(|owner| std::fs::write(path.join(OWNER), owner).unwrap());
            path
        };
        let computer = events::computer();
        let abandoned = old(".mr-ripper-9-9-1", Some(&computer));
        let kept = [
            old(".mr-ripper-9-9-2", Some("another computer")),
            old(".mr-ripper-9-9-3", None),
            old("My films", Some(&computer)),
        ];
        assert_eq!(tidy(dir.path()), 100 + computer.len() as u64);
        assert!(!abandoned.exists());
        assert!(kept.iter().all(|path| path.join("half.mkv").exists()));
        assert!(running.file("half.mkv").exists(), "a rip at work, in this program or another");
        let path = running.path.clone();
        drop(running);
        assert!(!path.exists());
    }
}
