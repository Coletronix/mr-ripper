//! A playable copy of the whole disc, which can be ripped from later.
use super::{Context, Meter, WorkDir, finish_file, open};
use crate::job::Phase;
use crate::naming::sanitize_component;
use mrr_core::{CancelToken, DiscKind, Error, Event, EventSink, Result, SECTOR, SectorReader, Source};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const CHUNK: u64 = 128;
/// A disc this damaged is better cleaned and tried again than copied with holes.
const MAX_BAD: u64 = 20_000;

/// Copies every sector, zeroing the ones that cannot be read. Returns how many those were.
pub(super) fn image(reader: &mut dyn SectorReader, out: &mut dyn Write, sink: &dyn EventSink, cancel: &CancelToken) -> Result<u64> {
    let total = reader.sector_count();
    let mut buffer = vec![0; CHUNK as usize * SECTOR];
    let mut meter = Meter::new();
    let mut bad = 0;
    let mut lba = 0;
    while lba < total {
        cancel.check()?;
        let count = CHUNK.min(total - lba);
        let chunk = &mut buffer[..count as usize * SECTOR];
        if reader.read_sectors(lba, chunk).is_err() {
            for (index, sector) in chunk.as_chunks_mut::<SECTOR>().0.iter_mut().enumerate() {
                cancel.check()?;
                let at = lba + index as u64;
                let recovered = (0..3).any(|_| reader.read_sectors(at, sector).is_ok());
                sink.send(Event::SectorIssue { lba: at, count: 1, recovered });
                if !recovered {
                    sector.fill(0);
                    bad += 1;
                    if bad > MAX_BAD {
                        return Err(Error::BadSector { lba: at, reason: "too much of the disc cannot be read; clean it and try again".into() });
                    }
                }
            }
        }
        out.write_all(chunk)?;
        lba += count;
        if let Some(progress) = meter.tick(lba * SECTOR as u64, total * SECTOR as u64, Some(lba)) {
            sink.send(Event::Progress(progress));
        }
    }
    Ok(bad)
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
    context.need_space(disc.bytes)?;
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
            let bytes = std::fs::metadata(&copy)?.len();
            (finish_file(&copy, &job.spec.out_dir.join(format!("{name}.iso")))?, bytes)
        };
        job.send(Event::FileWritten { path, bytes });
        context.release(slot);
        return Ok(());
    }
    if disc.engine == "libbluray" {
        return Err(Error::other("a full copy of this Blu-ray needs MakeMKV; its titles can be ripped without it"));
    }
    job.send(Event::Step { name: "Copying the whole disc".into() });
    let work = WorkDir::new(&job.spec.out_dir, job.id)?;
    let mut source: Box<dyn SectorReader> = if disc.kind == DiscKind::Dvd {
        let scan = mrr_dvd::scan(&mut *open::files(context.source())?)?;
        open::dvd(context.source(), &scan, disc.protection.schemes.iter().any(|s| s == "CSS"))?
    } else {
        open::sectors(context.source())?
    };
    let part = work.file("disc.iso");
    let mut out = BufWriter::with_capacity(1 << 20, File::create(&part)?);
    let bad = image(&mut *source, &mut out, job, &job.cancel)?;
    out.into_inner().map_err(|e| Error::Io(e.into_error()))?.sync_all()?;
    if bad > 0 {
        job.warn(&format!("{bad} sectors could not be read and are blank in the copy"));
    }
    let path = finish_file(&part, &job.spec.out_dir.join(format!("{name}.iso")))?;
    let bytes = std::fs::metadata(&path)?.len();
    job.send(Event::FileWritten { path, bytes });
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
        assert_eq!(image(&mut Scratched, &mut out, &sink, &CancelToken::new()).unwrap(), 1);
        assert_eq!(out.len(), 300 * SECTOR);
        assert_eq!((out[199 * SECTOR], out[200 * SECTOR], out[201 * SECTOR]), (199, 0, 201));
        assert_eq!(*issues.lock().unwrap(), [200]);
    }
}
