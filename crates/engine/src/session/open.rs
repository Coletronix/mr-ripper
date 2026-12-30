//! Getting at a source's sectors and files.
use crate::settings::EngineChoice;
use crate::tools::Tools;
use mrr_bluray::{ALIGNED_UNIT, BdScan, ClipSource, PlainClips};
use mrr_core::{DiscFs, Error, FileSectorReader, FolderFs, Result, SECTOR, SectorReader, Source, Title};
use mrr_device::Drive;
use mrr_dvd::DvdScan;
use std::io::Read;


pub fn path_of(source: &Source) -> String {
    match source {
        Source::Drive(path) => path.clone(),
        Source::Iso(path) | Source::Folder(path) => path.to_string_lossy().into_owned(),
    }
}

/// The raw sectors of a drive or image; a folder has none.
pub fn sectors(source: &Source) -> Result<Box<dyn SectorReader>> {
    match source {
        Source::Drive(path) => Ok(Box::new(Drive::open(path)?)),
        Source::Iso(path) => Ok(Box::new(FileSectorReader::open(path)?)),
        Source::Folder(path) => Err(Error::other(format!("{} is a folder, not a disc image", path.display()))),
    }
}

pub fn files(source: &Source) -> Result<Box<dyn DiscFs>> {
    match source {
        Source::Folder(path) => {
            if !path.is_dir() {
                return Err(Error::NotFound(path.display().to_string()));
            }
            Ok(Box::new(FolderFs::new(path)))
        }
        _ => Ok(Box::new(mrr_discfs::open(sectors(source)?)?)),
    }
}

fn dvd_plain(source: &Source, scan: &DvdScan) -> Result<Box<dyn SectorReader>> {
    match source {
        Source::Folder(path) => mrr_dvd::folder_reader(Box::new(FolderFs::new(path)), scan),
        _ => sectors(source),
    }
}

/// Whether a title's packs are scrambled, judged by a sample from its middle.
pub fn dvd_scrambled(source: &Source, scan: &DvdScan, title: &Title) -> bool {
    let Ok(mut reader) = dvd_plain(source, scan) else { return false };
    let Some(&(first, end)) = title.regions.iter().max_by_key(|r| r.1 - r.0) else { return false };
    let from = first + (end - first) / 2;
    let count = (end - from).min(256) as usize;
    let mut buffer = vec![0; count * SECTOR];
    // A drive refuses to hand out scrambled sectors to a program that has not authenticated.
    if reader.read_sectors(from, &mut buffer).is_err() {
        return matches!(source, Source::Drive(_));
    }
    buffer.as_chunks::<SECTOR>().0.iter().any(|pack| mrr_dvd::mpeg::is_css_scrambled(pack))
}

/// The sectors of a DVD, descrambled by the user's libdvdcss when `css` is set.
pub fn dvd(source: &Source, scan: &DvdScan, css: bool) -> Result<Box<dyn SectorReader>> {
    if !css || matches!(source, Source::Folder(_)) {
        return dvd_plain(source, scan);
    }
    // Query exact sector count (SCSI READ CAPACITY or ISO size) before opening libdvdcss
    // so `CssReader::sector_count()` never falls back to `i32::MAX` or a stale blockdev size.
    let exact_sectors = sectors(source).ok().map(|s| s.sector_count()).filter(|&n| n > 0);
    let mut reader = mrr_dvd::open_css(&path_of(source))?;
    if let Some(n) = exact_sectors {
        reader.set_sector_count(n);
    }
    reader.configure_from_scan(scan);
    Ok(Box::new(reader))
}

fn first_unit(clips: &mut dyn ClipSource, title: &Title) -> Result<Vec<u8>> {
    let name = title.segments.split(',').next().unwrap_or("").trim();
    let mut unit = vec![0; ALIGNED_UNIT];
    clips.open_clip(name)?.read_exact(&mut unit)?;
    Ok(unit)
}

pub fn blu_ray_encrypted(source: &Source, scan: &BdScan) -> Result<bool> {
    let Some(title) = scan.titles.iter().max_by_key(|t| t.bytes) else { return Ok(false) };
    Ok(mrr_bluray::is_encrypted(&first_unit(&mut PlainClips::new(files(source)?), title)?))
}

/// Clips read through the user's libbluray, when it can really make sense of this disc.
pub fn libbluray(source: &Source, scan: &BdScan) -> Result<Box<dyn ClipSource>> {
    let mut clips = mrr_bluray::open_libbluray(&path_of(source))?;
    let title = scan.titles.iter().max_by_key(|t| t.bytes).ok_or_else(|| Error::NotFound("a title".into()))?;
    if mrr_bluray::is_encrypted(&first_unit(&mut clips, title)?) {
        return Err(Error::other("libbluray could not open this disc"));
    }
    Ok(Box::new(clips))
}

pub fn blu_ray(source: &Source, scan: &BdScan, engine: &str) -> Result<Box<dyn ClipSource>> {
    if engine == "libbluray" { libbluray(source, scan) } else { Ok(Box::new(PlainClips::new(files(source)?))) }
}

/// Whether MakeMKV may and can be used.
pub fn makemkv_allowed(choice: EngineChoice, tools: &Tools) -> bool {
    choice != EngineChoice::Native && tools.makemkvcon.is_some()
}

