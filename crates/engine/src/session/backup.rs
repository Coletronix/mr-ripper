//! A playable copy of the whole disc, which can be ripped from later.
use super::{Context, Meter, WorkDir, finish_file, open};
use crate::job::Phase;
use crate::naming::sanitize_component;
use mrr_core::{CancelToken, DiscKind, Error, Event, EventSink, Presence, Result, SECTOR, SectorReader, Source};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const CHUNK: u64 = 128;
/// A disc this damaged is better cleaned and tried again than copied with holes.
const MAX_BAD: u64 = 20_000;

/// Copies every sector, zeroing the ones that cannot be read. Returns which those were.
pub(super) fn image(reader: &mut dyn SectorReader, out: &mut dyn Write, sink: &dyn EventSink, cancel: &CancelToken) -> Result<Vec<u64>> {
    let total = reader.sector_count();
    if total == 0 {
        return Err(Error::other("disc reported 0 readable sectors; cannot create an ISO image"));
    }
    let mut buffer = vec![0; CHUNK as usize * SECTOR];
    let mut meter = Meter::new();
    let mut bad = Vec::new();
    let mut presence = Presence::default();
    let mut lba = 0;
    while lba < total {
        cancel.check()?;
        let count = CHUNK.min(total - lba);
        let chunk = &mut buffer[..count as usize * SECTOR];
        match reader.read_sectors(lba, chunk) {
            Ok(()) => presence.saw(lba),
            Err(err @ (Error::NoDisc | Error::Protected { .. } | Error::Cancelled)) => return Err(err),
            Err(_) => {
                presence.check_reader(reader)?;
                let bad_before = bad.len();
                for (index, sector) in chunk.as_chunks_mut::<SECTOR>().0.iter_mut().enumerate() {
                    cancel.check()?;
                    let at = lba + index as u64;
                    let mut recovered = false;
                    // Copy-protected discs have hundreds of deliberate errors, which no retry gets past.
                    for _ in 0..if bad.len() < 50 { 3 } else { 1 } {
                        match reader.read_sectors(at, sector) {
                            Ok(()) => {
                                recovered = true;
                                presence.saw(at);
                                break;
                            }
                            Err(err @ (Error::NoDisc | Error::Protected { .. } | Error::Cancelled)) => return Err(err),
                            Err(_) => {}
                        }
                    }
                    sink.send(Event::SectorIssue { lba: at, count: 1, recovered });
                    if !recovered {
                        sector.fill(0);
                        bad.push(at);
                        if bad.len() as u64 > MAX_BAD {
                            return Err(Error::BadSector { lba: at, reason: "too much of the disc cannot be read; clean it and try again".into() });
                        }
                    }
                }
                // It may also have gone away in the middle of these.
                if bad.len() > bad_before {
                    presence.check_reader(reader)?;
                }
            }
        }
        out.write_all(chunk)?;
        lba += count;
        if let Some(progress) = meter.tick(lba * SECTOR as u64, total * SECTOR as u64, Some(lba)) {
            sink.send(Event::Progress(progress));
        }
    }
    if bad.len() as u64 == total {
        return Err(Error::other("not one sector of the disc could be read"));
    }
    Ok(bad)
}

/// Copies all sectors from `source` to `<out_dir>/<name>.iso` with crash-safe fsync and size check.
fn copy_sectors_to_iso(context: &Context<'_>, source: &mut dyn SectorReader, name: &str) -> Result<()> {
    let job = context.job;
    let expected_bytes = source.sector_count().saturating_mul(SECTOR as u64);
    if expected_bytes == 0 {
        return Err(Error::other("disc reported 0 readable sectors; cannot create an ISO image"));
    }
    context.need_space(expected_bytes)?;
    let work = WorkDir::new(&job.spec.out_dir, job.id)?;
    let part = work.file("disc.iso");
    let mut out = BufWriter::with_capacity(1 << 20, File::create(&part)?);
    let bad = image(source, &mut out, job, &job.cancel)?;
    out.into_inner().map_err(|e| Error::Io(e.into_error()))?.sync_all()?;
    let part_bytes = std::fs::metadata(&part)?.len();
    if part_bytes != expected_bytes {
        return Err(Error::other(format!(
            "incomplete ISO image: wrote {part_bytes} bytes, expected {expected_bytes} bytes"
        )));
    }
    if !bad.is_empty() {
        job.warn(&format!("{} sectors could not be read and are blank in the copy", bad.len()));
    }
    let path = finish_file(&part, &job.spec.out_dir.join(format!("{name}.iso")))?;
    crate::game::sync_dir(&job.spec.out_dir);
    let bytes = std::fs::metadata(&path)?.len();
    job.send(Event::FileWritten { path, bytes });
    Ok(())
}

/// Pulls the entire disc into a single verified `.iso` image file.
pub fn run_iso(context: &Context<'_>, requested_name: &str) -> Result<()> {
    let job = context.job;
    let disc = &job.spec.disc;
    if disc.kind == DiscKind::AudioCd {
        return Err(Error::other("an audio CD cannot be saved as a 2048-byte ISO image; rip its audio tracks instead"));
    }
    if matches!(context.source(), Source::Folder(_)) {
        return Err(Error::other("a folder on disk has no raw disc sectors to copy into an ISO image"));
    }
    let raw_name = if !requested_name.trim().is_empty() {
        requested_name.trim()
    } else if !disc.name.trim().is_empty() {
        disc.name.trim()
    } else if !disc.label.trim().is_empty() {
        disc.label.trim()
    } else {
        "Disc"
    };
    let name = sanitize_component(raw_name);
    let reader = context.reader();
    let slot = reader.acquire(&job.cancel)?;
    job.set_phase(Phase::Reading);
    if disc.bytes > 0 {
        context.need_space(disc.bytes)?;
    }
    job.state().steps = (0, 1);

    let css = disc.kind == DiscKind::Dvd && disc.protection.schemes.iter().any(|s| s == "CSS");
    if css && !mrr_dvd::css_available() {
        if let Some(tool) = context.tools.makemkvcon.as_ref()
            && matches!(context.source(), Source::Drive(_))
        {
            job.send(Event::Step { name: "Copying the DVD to ISO with MakeMKV".into() });
            let meter = Mutex::new(Meter::new());
            let sink = |event: Event| match event {
                Event::Progress(p) => {
                    let done = (disc.bytes as f64 * f64::from(p.fraction())) as u64;
                    let report = meter.lock().unwrap_or_else(|e| e.into_inner()).tick(done, disc.bytes, None);
                    if let Some(report) = report {
                        job.send(Event::Progress(report));
                    }
                }
                other => job.send(other),
            };
            let work = WorkDir::new(&job.spec.out_dir, job.id)?;
            let copy = work.file("disc.iso");
            crate::makemkv::backup(tool, context.source(), &copy, &sink, &job.cancel)?;
            // MakeMKV may write a VIDEO_TS folder rather than an image: that is no ISO, whatever its name.
            if copy.is_dir() {
                return Err(Error::other(
                    "MakeMKV saved this DVD as a folder, not an ISO image; use Back up disc for a folder copy, or install libdvdcss to save an ISO",
                ));
            }
            if let Ok(file) = File::open(&copy) {
                let _ = file.sync_all();
            }
            let bytes = std::fs::metadata(&copy)?.len();
            let expected = disc.sectors.saturating_mul(SECTOR as u64);
            if bytes == 0 || (expected > 0 && bytes != expected) {
                return Err(Error::other(format!("incomplete ISO image from MakeMKV: {bytes} bytes, expected {expected} bytes")));
            }
            let path = finish_file(&copy, &job.spec.out_dir.join(format!("{name}.iso")))?;
            crate::game::sync_dir(&job.spec.out_dir);
            job.send(Event::FileWritten { path, bytes });
            context.release(slot);
            return Ok(());
        }
        return Err(Error::Protected {
            what: if disc.name.is_empty() { "DVD".into() } else { disc.name.clone() },
            hint: disc.protection.hint.clone().unwrap_or_else(|| {
                "This DVD is CSS-encrypted; install libdvdcss or MakeMKV to copy it to an ISO image.".into()
            }),
        });
    }

    if matches!(disc.kind, DiscKind::BluRay | DiscKind::UltraHd) && !disc.protection.schemes.is_empty() {
        job.warn(&format!(
            "This disc is copy-protected ({}); the saved ISO is a raw 1:1 image and stays encrypted. Use Back up disc for a decrypted folder copy.",
            disc.protection.schemes.join(", ")
        ));
    }

    job.send(Event::Step { name: "Copying the disc to ISO".into() });
    let mut source: Box<dyn SectorReader> = if css {
        let scan = mrr_dvd::scan(&mut *open::files(context.source())?)?;
        open::dvd(context.source(), &scan, true)?
    } else {
        open::sectors(context.source())?
    };
    copy_sectors_to_iso(context, &mut *source, &name)?;
    drop(source);
    context.release(slot);
    Ok(())
}

pub fn run(context: &Context<'_>) -> Result<()> {
    let job = context.job;
    let disc = &job.spec.disc;
    if disc.kind == DiscKind::AudioCd {
        return Err(Error::other("rip an audio CD's tracks instead: a CD has no image that players can open"));
    }
    if matches!(context.source(), Source::Folder(_)) && disc.engine != "makemkv" {
        return Err(Error::other("this is already a copy on your computer"));
    }
    if !disc.protection.readable {
        return Err(Error::Protected { what: disc.name.clone(), hint: disc.protection.hint.clone().unwrap_or_default() });
    }
    let name = sanitize_component(if disc.name.is_empty() { "Disc" } else { &disc.name });
    let reader = context.reader();
    let slot = reader.acquire(&job.cancel)?;
    job.set_phase(Phase::Reading);
    if disc.bytes > 0 {
        context.need_space(disc.bytes)?;
    }
    job.state().steps = (0, 1);
    // libbluray opens single clips, not the disc as a whole.
    if disc.engine == "makemkv" || (disc.engine == "libbluray" && context.tools.makemkvcon.is_some()) {
        job.send(Event::Step { name: "Copying the disc with MakeMKV".into() });
        let tool = context.tools.require_makemkvcon()?;
        // MakeMKV only tells how far it is; the size of the disc makes a speed and a time of that.
        let meter = Mutex::new(Meter::new());
        let sink = |event: Event| match event {
            Event::Progress(p) => {
                let done = (disc.bytes as f64 * f64::from(p.fraction())) as u64;
                let report = meter.lock().unwrap_or_else(|e| e.into_inner()).tick(done, disc.bytes, None);
                if let Some(report) = report {
                    job.send(Event::Progress(report));
                }
            }
            other => job.send(other),
        };
        let work = WorkDir::new(&job.spec.out_dir, job.id)?;
        let copy = work.file(if disc.kind == DiscKind::Dvd { "disc.iso" } else { "disc" });
        crate::makemkv::backup(tool, context.source(), &copy, &sink, &job.cancel)?;
        let (path, bytes) = if copy.is_dir() {
            let bytes = folder_size(&copy);
            (finish_folder(&copy, &job.spec.out_dir, &name)?, bytes)
        } else {
            if let Ok(file) = File::open(&copy) {
                let _ = file.sync_all();
            }
            let bytes = std::fs::metadata(&copy)?.len();
            (finish_file(&copy, &job.spec.out_dir.join(format!("{name}.iso")))?, bytes)
        };
        crate::game::sync_dir(&job.spec.out_dir);
        job.send(Event::FileWritten { path, bytes });
        context.release(slot);
        return Ok(());
    }
    if disc.engine == "libbluray" {
        return Err(Error::other("a full copy of this Blu-ray needs MakeMKV; its titles can be ripped without it"));
    }
    job.send(Event::Step { name: "Copying the whole disc".into() });
    let css = disc.kind == DiscKind::Dvd && disc.protection.schemes.iter().any(|s| s == "CSS");
    let mut source: Box<dyn SectorReader> = if css {
        let scan = mrr_dvd::scan(&mut *open::files(context.source())?)?;
        open::dvd(context.source(), &scan, true)?
    } else {
        open::sectors(context.source())?
    };
    copy_sectors_to_iso(context, &mut *source, &name)?;
    drop(source);
    context.release(slot);
    Ok(())
}

/// Moves a finished folder to its final name without replacing anything. Not `finish_file`: a folder has no extension,
/// even when its name has a dot in it.
fn finish_folder(from: &Path, parent: &Path, name: &str) -> Result<PathBuf> {
    let free = |n: u32| parent.join(if n == 1 { name.to_owned() } else { format!("{name} ({n})") });
    let to = (1..).map(free).find(|path| !path.exists()).unwrap_or_else(|| parent.join(name));
    std::fs::rename(from, &to)?;
    Ok(to)
}

fn folder_size(path: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else { return 0 };
    entries
        .flatten()
        .map(|e| match e.metadata() {
            Ok(meta) if meta.is_dir() => folder_size(&e.path()),
            Ok(meta) => meta.len(),
            Err(_) => 0,
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct Scratched;
    impl SectorReader for Scratched {
        fn sector_count(&self) -> u64 {
            300
        }
        fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
            let end = lba + (buf.len() / SECTOR) as u64;
            if (lba..end).contains(&200) {
                return Err(Error::BadSector { lba: 200, reason: "scratch".into() });
            }
            for (i, sector) in buf.as_chunks_mut::<SECTOR>().0.iter_mut().enumerate() {
                sector.fill((lba + i as u64) as u8);
            }
            Ok(())
        }
    }

    #[test]
    fn one_bad_sector_leaves_the_rest_intact() {
        let issues = Mutex::new(Vec::new());
        let sink = |event: Event| {
            if let Event::SectorIssue { lba, recovered: false, .. } = event {
                issues.lock().unwrap().push(lba);
            }
        };
        let mut out = Vec::new();
        assert_eq!(image(&mut Scratched, &mut out, &sink, &CancelToken::new()).unwrap(), [200]);
        assert_eq!(out.len(), 300 * SECTOR);
        assert_eq!((out[199 * SECTOR], out[200 * SECTOR], out[201 * SECTOR]), (199, 0, 201));
        assert_eq!(*issues.lock().unwrap(), [200]);
    }

    #[test]
    fn a_source_that_goes_away_is_no_damage() {
        /// A drive that was pulled out, or a share that went offline, with only a little left to read.
        struct Unplugged;
        impl SectorReader for Unplugged {
            fn sector_count(&self) -> u64 {
                1000
            }
            fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
                GONE.with(|gone| gone.set(gone.get() || lba + (buf.len() / SECTOR) as u64 > 900));
                if GONE.with(|gone| gone.get()) { Err(Error::other("SG_IO host error")) } else { Ok(()) }
            }
        }
        thread_local!(static GONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
        let mut out = Vec::new();
        let result = image(&mut Unplugged, &mut out, &mrr_core::NullSink, &CancelToken::new());
        assert!(matches!(result, Err(Error::NoDisc)), "{result:?}");
    }

    #[test]
    fn a_disc_of_which_nothing_can_be_read_is_no_copy() {
        struct Dead;
        impl SectorReader for Dead {
            fn sector_count(&self) -> u64 {
                300
            }
            fn read_sectors(&mut self, lba: u64, _: &mut [u8]) -> Result<()> {
                Err(Error::BadSector { lba, reason: "dirt".into() })
            }
        }
        assert!(image(&mut Dead, &mut Vec::new(), &mrr_core::NullSink, &CancelToken::new()).is_err());
    }

    #[test]
    fn empty_reader_and_protected_errors_fail_immediately() {
        struct Empty;
        impl SectorReader for Empty {
            fn sector_count(&self) -> u64 { 0 }
            fn read_sectors(&mut self, _: u64, _: &mut [u8]) -> Result<()> { Ok(()) }
        }
        let mut out = Vec::new();
        assert!(image(&mut Empty, &mut out, &mrr_core::NullSink, &CancelToken::new()).is_err());

        struct Locked(u32);
        impl SectorReader for Locked {
            fn sector_count(&self) -> u64 { 100 }
            fn read_sectors(&mut self, _: u64, _: &mut [u8]) -> Result<()> {
                self.0 += 1;
                Err(Error::Protected { what: "DVD".into(), hint: "needs CSS".into() })
            }
        }
        let mut locked = Locked(0);
        let err = image(&mut locked, &mut out, &mrr_core::NullSink, &CancelToken::new()).unwrap_err();
        assert!(matches!(err, Error::Protected { .. }));
        assert_eq!(locked.0, 1, "must not waste retries on a copy-protected error");
    }

    #[test]
    fn run_iso_writes_complete_verified_iso() {
        use crate::job::{Job, JobSpec, Work};
        use crate::queue::Resources;
        use crate::settings::Settings;
        use crate::tools::Tools;
        use mrr_core::Disc;
        use std::sync::Arc;

        let dir = std::env::temp_dir().join(format!("mrr-iso-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("source.iso");
        let payload: Vec<u8> = (0..(16 * SECTOR)).map(|i| (i % 251) as u8).collect();
        std::fs::write(&src, &payload).unwrap();
        let out_dir = dir.join("out");
        std::fs::create_dir_all(&out_dir).unwrap();

        let spec = JobSpec {
            source: Source::Iso(src),
            disc: Disc { kind: DiscKind::Unknown, name: "Raw Test".into(), sectors: 16, bytes: payload.len() as u64, ..Default::default() },
            work: Work::Iso { name: "My Raw Disc".into() },
            out_dir: out_dir.clone(),
            film: None,
        };
        let job = Job::new(1, spec, Arc::new(|| {}));
        let settings = Settings::default();
        let tools = Tools::default();
        let resources = Resources::default();
        crate::session::run(&job, &settings, &tools, &resources).unwrap();

        let expected = out_dir.join("My Raw Disc.iso");
        assert!(expected.is_file());
        assert_eq!(std::fs::read(&expected).unwrap(), payload);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
