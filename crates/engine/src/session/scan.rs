//! Finding out what is on a disc.
use super::{Scan, open};
use crate::settings::{EngineChoice, Settings};
use crate::setup;
use crate::titles;
use crate::tools::Tools;
use mrr_core::{
    Album, CancelToken, CdDrive, Disc, DiscFs, DiscKind, Error, Event, EventSink, Need, Protection, Result, SECTOR, SectorReader, Source, Title, Toc,
};
use mrr_device::{Drive, MediaState};
use std::time::Duration;

/// MakeMKV numbers its titles after dropping short ones, so scanning and ripping must agree on what is short.
pub(super) const MAKEMKV_MIN_SECONDS: u32 = 10;

pub fn scan(source: &Source, settings: &Settings, tools: &Tools, sink: &dyn EventSink, cancel: &CancelToken) -> Result<Scan> {
    let step = |name: &str| sink.send(Event::Step { name: name.to_owned() });
    step("Looking at the disc");
    let mut aacs = false;
    let mut css = false;
    let mut sectors = 0;
    // A mixed-mode CD (data track first, then audio): kept so that it is still read as an
    // audio CD when its data track turns out not to hold a game.
    let mut mixed_toc: Option<Toc> = None;
    match source {
        Source::Drive(path) => {
            if let Some(need) = setup::drive_need(path) {
                return Err(Error::Blocked { need, message: setup::words(need).0.into() });
            }
            let mut drive = Drive::open(path)?;
            wait_until_ready(&mut drive, cancel)?;
            let profile = drive.profile()?;
            if profile.is_cd() {
                let toc = drive.toc()?;
                let has_audio = toc.entries.iter().any(|e| e.is_audio());
                let first_is_data = toc.entries.first().is_some_and(|e| !e.is_audio());
                if has_audio && !first_is_data {
                    return audio_cd(&mut drive, toc, settings, sink, cancel);
                }
                if has_audio {
                    mixed_toc = Some(toc);
                }
            }
            aacs = profile.is_bd() && drive.blu_ray_has_aacs().ok().flatten() == Some(true);
            css = profile.is_dvd() && drive.dvd_has_css().ok().flatten() == Some(true);
            sectors = drive.sector_count();
        }
        Source::Iso(path) => {
            sectors = std::fs::metadata(path).map_err(|e| Error::other(format!("{}: {e}", path.display())))?.len() / SECTOR as u64;
            if let Some(scan) = nintendo_image(path, sectors) {
                return Ok(scan);
            }
        }
        Source::Folder(_) => {}
    }
    cancel.check()?;

    step("Reading the disc's files");
    let opened = open::files(source);
    if opened.is_err()
        && let (Some(toc), Source::Drive(path)) = (mixed_toc.take(), source)
    {
        // The data track has no filesystem we read: the audio tracks are still there.
        let mut drive = Drive::open(path)?;
        return audio_cd(&mut drive, toc, settings, sink, cancel);
    }
    if let Err(Error::Malformed(ref reason)) = opened
        && let Source::Drive(path) = source
        && sectors > 0
        && let Some(raw_scan) = raw_drive_fallback(path, sectors, reason, sink)?
    {
        return Ok(raw_scan);
    }
    let mut fs = opened.map_err(|error| match (source, error) {
        (Source::Iso(path), Error::Malformed(reason)) => {
            sink.info(&reason);
            Error::other(format!("{} is not a disc image", path.display()))
        }
        (_, error) => error,
    })?;
    let label = fs.volume_label();
    let mut disc = Disc { label: label.clone(), name: titles::clean_label(&label), sectors, bytes: sectors * SECTOR as u64, ..Default::default() };
    if fs.exists("BDMV/PLAYLIST") || fs.exists("BDMV/BACKUP/PLAYLIST") {
        blu_ray(&mut disc, fs, source, aacs, settings, tools, sink, cancel)?;
    } else if fs.exists("VIDEO_TS/VIDEO_TS.IFO") || fs.exists("VIDEO_TS/VIDEO_TS.BUP") {
        dvd(&mut disc, fs, source, css, settings, tools, sink, cancel)?;
    } else if let Some(detected) = crate::game::detect(&mut *fs, mixed_toc.is_some()) {
        disc.kind = DiscKind::Game;
        disc.name = detected.title;
        disc.game = Some(detected.info);
        disc.engine = "native".into();
        disc.protection.readable = true;
        if disc.bytes == 0
            && let Source::Folder(path) = source
        {
            disc.bytes = folder_bytes(path);
        }
        return Ok(Scan { disc, ..Default::default() });
    } else if let Source::Folder(path) = source {
        return Err(Error::other(format!("{} is not a disc folder; it should hold VIDEO_TS, BDMV, or a game disc", path.display())));
    } else if let (Some(toc), Source::Drive(path)) = (mixed_toc, source) {
        drop(fs);
        let mut drive = Drive::open(path)?;
        return audio_cd(&mut drive, toc, settings, sink, cancel);
    } else {
        disc.kind = DiscKind::Data;
        disc.engine = "native".into();
        disc.protection.readable = true;
        return Ok(Scan { disc, ..Default::default() });
    }
    if disc.bytes == 0 {
        disc.bytes = disc.titles.iter().filter(|t| t.duplicate_of.is_none()).map(|t| t.bytes).sum();
    }
    if disc.sectors == 0 {
        disc.sectors = disc.titles.iter().flat_map(|t| &t.regions).map(|r| r.1).max().unwrap_or(0);
    }
    tidy(&mut disc, settings.min_title_seconds);
    if disc.titles.is_empty() {
        return Err(Error::NotFound("anything to play".into()));
    }
    Ok(Scan { disc, ..Default::default() })
}

/// A GameCube or Wii disc image, known by the magic number in its header.
fn nintendo_image(path: &std::path::Path, sectors: u64) -> Option<Scan> {
    use std::io::Read;
    let mut header = [0u8; 0x400];
    let mut file = std::fs::File::open(path).ok()?;
    file.read_exact(&mut header).ok()?;
    let detected = crate::game::detect_nintendo(&header)?;
    let disc = Disc {
        kind: DiscKind::Game,
        label: detected.info.volume_label.clone(),
        name: detected.title,
        sectors,
        bytes: sectors * SECTOR as u64,
        game: Some(detected.info),
        engine: "native".into(),
        protection: Protection { readable: true, ..Default::default() },
        ..Default::default()
    };
    Some(Scan { disc, ..Default::default() })
}

fn folder_bytes(path: &std::path::Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else { return 0 };
    entries
        .flatten()
        .map(|e| match e.metadata() {
            Ok(meta) if meta.is_dir() => folder_bytes(&e.path()),
            Ok(meta) => meta.len(),
            Err(_) => 0,
        })
        .sum()
}

/// A disc in a drive that has readable 2048-byte sectors but no UDF/ISO 9660 filesystem
/// (for example a Nintendo GameCube/Wii disc in a compatible drive, an HFS/Mac disc, or a raw
/// console/data image). Verifies sector 0 is actually readable before allowing raw ISO imaging.
fn raw_drive_fallback(path: &str, sectors: u64, reason: &str, sink: &dyn EventSink) -> Result<Option<Scan>> {
    let mut drive = Drive::open(path)?;
    let mut sector0 = [0u8; SECTOR];
    match drive.read_sectors(0, &mut sector0) {
        Ok(()) => {}
        Err(err @ (Error::NoDisc | Error::Protected { .. })) => return Err(err),
        Err(_) => return Ok(None),
    }
    if let Some(detected) = crate::game::detect_nintendo(&sector0) {
        let disc = Disc {
            kind: DiscKind::Game,
            label: detected.info.volume_label.clone(),
            name: detected.title,
            sectors,
            bytes: sectors * SECTOR as u64,
            game: Some(detected.info),
            engine: "native".into(),
            protection: Protection { readable: true, ..Default::default() },
            ..Default::default()
        };
        return Ok(Some(Scan { disc, ..Default::default() }));
    }
    sink.info(&format!("No UDF or ISO 9660 filesystem was found ({reason}); the raw disc sectors can still be copied to an ISO image"));
    let disc = Disc {
        kind: DiscKind::Unknown,
        sectors,
        bytes: sectors * SECTOR as u64,
        engine: "native".into(),
        protection: Protection { readable: true, ..Default::default() },
        ..Default::default()
    };
    Ok(Some(Scan { disc, ..Default::default() }))
}

/// A disc that was just put in needs some seconds to spin up.
fn wait_until_ready(drive: &mut Drive, cancel: &CancelToken) -> Result<()> {
    for _ in 0..60 {
        cancel.check()?;
        match drive.media_state()? {
            MediaState::Ready => return Ok(()),
            MediaState::Loading => std::thread::sleep(Duration::from_millis(500)),
            MediaState::NoDisc | MediaState::TrayOpen => return Err(Error::NoDisc),
            MediaState::Incompatible => return Err(incompatible_disc_error(drive)),
        }
    }
    Err(Error::other("the drive did not get ready; the disc may be dirty or upside down"))
}

fn incompatible_disc_error(drive: &Drive) -> Error {
    let info = drive.info();
    let model = info.display_name();
    let fw = if info.firmware.is_empty() { String::new() } else { format!(", fw {}", info.firmware) };
    Error::other(format!(
        "this drive ({model}{fw}) cannot read the disc in the tray (incompatible or unrecognized medium). \
         This happens with 4K UHD Blu-rays on non-UHD drives, Nintendo GameCube/Wii/Wii U discs, HD DVDs, \
         or an upside-down or damaged disc"
    ))
}

/// Leaves out titles too short to matter, unless that leaves nothing, and says which one is the film.
fn tidy(disc: &mut Disc, min_seconds: u32) {
    let long = |t: &Title| t.duration.as_secs() >= u64::from(min_seconds);
    if disc.titles.iter().any(long) {
        disc.titles.retain(long);
    }
    for title in &mut disc.titles {
        // Many discs mark the very end as well, which players would show as an empty last chapter.
        let end = title.duration.saturating_sub(Duration::from_secs(1));
        title.chapters.retain(|&start| start.is_zero() || start < end);
    }
    titles::rank(&mut disc.titles);
}

/// Keeps what our own scan found and says what is in the way of ripping it.
fn unreadable(disc: &mut Disc, need: Need) {
    disc.protection.readable = false;
    disc.protection.hint = Some(setup::words(need).1.to_owned());
    disc.protection.needs = vec![need];
}

#[allow(clippy::too_many_arguments)]
fn blu_ray(
    disc: &mut Disc, mut fs: Box<dyn DiscFs>, source: &Source, aacs: bool, settings: &Settings, tools: &Tools, sink: &dyn EventSink, cancel: &CancelToken,
) -> Result<()> {
    let native = mrr_bluray::scan(&mut *fs);
    let bd_plus = fs.list("BDSVM").is_ok_and(|files| !files.is_empty());
    let aacs_files = fs.exists("AACS");
    drop(fs);
    let native = match native {
        Ok(scan) => Some(scan),
        Err(error) if open::makemkv_allowed(settings.engine, tools) => {
            sink.warn(&format!("The disc's playlists are unusual ({error}); leaving them to MakeMKV"));
            None
        }
        Err(error) => return Err(error),
    };
    disc.kind = if native.as_ref().is_some_and(|n| n.uhd) { DiscKind::UltraHd } else { DiscKind::BluRay };
    if let Some(name) = native.as_ref().and_then(|n| n.meta_title.as_deref()).map(str::trim).filter(|n| !n.is_empty()) {
        disc.name = name.to_owned();
    }
    let encrypted = match &native {
        Some(scan) => open::blu_ray_encrypted(source, scan).unwrap_or(aacs || aacs_files),
        None => aacs || aacs_files,
    };
    if encrypted {
        disc.protection.schemes.push(if disc.kind == DiscKind::UltraHd { "AACS 2".into() } else { "AACS".into() });
        if bd_plus {
            disc.protection.schemes.push("BD+".into());
        }
    }
    disc.protection.readable = true;
    cancel.check()?;

    if settings.engine != EngineChoice::MakeMkv
        && let Some(scan) = &native
    {
        disc.titles = scan.titles.clone();
        disc.engine = "native".into();
        if !encrypted {
            return Ok(());
        }
        sink.send(Event::Step { name: "Unlocking the disc".into() });
        match open::libbluray(source, scan) {
            Ok(_) => {
                sink.info("Reading through libbluray");
                disc.engine = "libbluray".into();
                return Ok(());
            }
            Err(error) => sink.info(&format!("libbluray cannot open this disc: {error}")),
        }
    }
    if open::makemkv_allowed(settings.engine, tools) {
        return makemkv(disc, native.map(|n| n.titles).unwrap_or_default(), source, tools, sink, cancel);
    }
    if settings.engine == EngineChoice::MakeMkv {
        tools.require_makemkvcon()?;
    }
    unreadable(disc, Need::MakeMkv);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn dvd(
    disc: &mut Disc, mut fs: Box<dyn DiscFs>, source: &Source, css: bool, settings: &Settings, tools: &Tools, sink: &dyn EventSink, cancel: &CancelToken,
) -> Result<()> {
    disc.kind = DiscKind::Dvd;
    let native = mrr_dvd::scan(&mut *fs);
    drop(fs);
    let native = match native {
        Ok(scan) => Some(scan),
        Err(error) if open::makemkv_allowed(settings.engine, tools) => {
            sink.warn(&format!("The disc's structure is unusual ({error}); leaving it to MakeMKV"));
            None
        }
        Err(error) => return Err(error),
    };
    let longest = native.as_ref().and_then(|n| n.titles.iter().max_by_key(|t| t.duration));
    let scrambled = css || native.as_ref().zip(longest).is_some_and(|(scan, title)| open::dvd_scrambled(source, scan, title));
    if scrambled {
        disc.protection.schemes.push("CSS".into());
    }
    disc.protection.readable = true;
    cancel.check()?;

    if settings.engine != EngineChoice::MakeMkv
        && let Some(scan) = &native
    {
        disc.titles = scan.titles.clone();
        disc.engine = "native".into();
        if !scrambled || mrr_dvd::css_available() {
            return Ok(());
        }
    }
    if open::makemkv_allowed(settings.engine, tools) {
        return makemkv(disc, native.map(|n| n.titles).unwrap_or_default(), source, tools, sink, cancel);
    }
    if settings.engine == EngineChoice::MakeMkv {
        tools.require_makemkvcon()?;
    }
    unreadable(disc, Need::DvdReader);
    Ok(())
}

/// Lets MakeMKV scan, and adds what only our own scan knows: sectors, chapter times and the disc's own name.
fn makemkv(disc: &mut Disc, native: Vec<Title>, source: &Source, tools: &Tools, sink: &dyn EventSink, cancel: &CancelToken) -> Result<()> {
    let tool = tools.require_makemkvcon()?;
    sink.send(Event::Step { name: "Opening the disc with MakeMKV".into() });
    let theirs = match crate::makemkv::scan(tool, source, MAKEMKV_MIN_SECONDS, sink, cancel) {
        Ok(theirs) => theirs,
        // The titles are known all the same; the user sees them next to what has to be done.
        Err(Error::Blocked { need, message }) if !native.is_empty() => {
            sink.warn(&message);
            disc.titles = native;
            unreadable(disc, need);
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    disc.protection.needs = theirs.protection.needs.clone();
    if disc.kind != DiscKind::Dvd && matches!(source, Source::Drive(path) if setup::lacks_driver(path)) {
        disc.protection.needs.push(Need::DriveDriver);
    }
    disc.engine = "makemkv".into();
    if theirs.kind == DiscKind::UltraHd {
        disc.kind = DiscKind::UltraHd;
    }
    // MakeMKV's own name for the disc is better cased than a volume label.
    if disc.name == titles::clean_label(&disc.label) && !theirs.name.trim().is_empty() {
        disc.name = theirs.name.trim().to_owned();
    }
    for scheme in theirs.protection.schemes {
        if !disc.protection.schemes.iter().any(|s| s.starts_with(&scheme)) {
            disc.protection.schemes.push(scheme);
        }
    }
    disc.titles = theirs.titles;
    for title in &mut disc.titles {
        let Some(ours) = native.iter().find(|n| !n.origin.is_empty() && title.origin.starts_with(&n.origin)) else { continue };
        title.regions = ours.regions.clone();
        if ours.chapters.len() >= title.chapters.len() {
            title.chapters = ours.chapters.clone();
        }
    }
    Ok(())
}

fn audio_cd(drive: &mut Drive, toc: Toc, settings: &Settings, sink: &dyn EventSink, cancel: &CancelToken) -> Result<Scan> {
    sink.send(Event::Step { name: "Reading the track list".into() });
    let mut tracks = mrr_cdda::disc_tracks(&toc);
    let mut albums: Vec<Album> = Vec::new();
    match drive.cd_text() {
        Ok(Some(packs)) => match mrr_cdda::cdtext::parse(&packs) {
            Ok(album) if !album.title.is_empty() || !album.tracks.is_empty() => albums.push(album),
            Ok(_) => {}
            Err(error) => sink.info(&format!("CD-Text is damaged: {error}")),
        },
        Ok(None) => {}
        Err(error) => sink.info(&format!("CD-Text could not be read: {error}")),
    }
    let barcode = drive.catalog_number().ok().flatten();
    for track in &mut tracks {
        cancel.check()?;
        if track.audio {
            track.isrc = drive.isrc(track.number).ok().flatten();
        }
    }
    cancel.check()?;
    if settings.online_metadata {
        sink.send(Event::Step { name: "Looking the album up".into() });
        match mrr_cdda::musicbrainz::lookup(&toc) {
            Ok(mut found) => {
                sink.info(&format!("MusicBrainz knows {} matching releases", found.len()));
                // The barcode on the disc tells pressings apart.
                if let Some(code) = &barcode {
                    found.sort_by_key(|album| album.barcode.trim_start_matches('0') != code.trim_start_matches('0'));
                }
                for album in &mut found {
                    album.disc_number = album.disc_number.max(1);
                }
                if let Some(best) = found.first_mut() {
                    match mrr_cdda::musicbrainz::fetch_cover(&best.musicbrainz_release) {
                        Ok(cover) => best.cover = cover,
                        Err(error) => sink.info(&format!("No cover: {error}")),
                    }
                }
                found.append(&mut albums);
                albums = found;
            }
            Err(error) => sink.warn(&format!("MusicBrainz could not be asked: {error}")),
        }
    }
    if let Some(best) = albums.first() {
        for track in &mut tracks {
            if let Some(meta) = best.tracks.iter().find(|m| m.number == track.number) {
                track.title = meta.title.clone();
                track.artist = meta.artist.clone();
            }
        }
    }
    if albums.is_empty() {
        albums.push(Album { disc_number: 1, disc_total: 1, ..Default::default() });
    }
    if let Some(code) = barcode {
        for album in albums.iter_mut().filter(|a| a.barcode.is_empty()) {
            album.barcode = code.clone();
        }
    }
    let name = albums.first().map(|a| a.title.clone()).unwrap_or_default();
    let sectors = u64::from(toc.leadout);
    let disc = Disc {
        kind: DiscKind::AudioCd,
        name,
        bytes: sectors * mrr_core::CD_SECTOR as u64,
        sectors,
        protection: Protection { readable: true, ..Default::default() },
        tracks,
        engine: "native".into(),
        ..Default::default()
    };
    Ok(Scan { disc, albums, toc: Some(toc) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_titles_and_end_marks_are_left_out() {
        let title = |id, seconds: u64, chapters: &[u64]| Title {
            id,
            duration: Duration::from_millis(seconds * 1000 + 72),
            chapters: chapters.iter().map(|&c| Duration::from_secs(c)).collect(),
            ..Default::default()
        };
        let mut disc = Disc { titles: vec![title(1, 5931, &[0, 474, 5304, 5931]), title(2, 30, &[0])], ..Default::default() };
        tidy(&mut disc, 120);
        assert_eq!(disc.titles.len(), 1);
        assert_eq!(disc.titles[0].chapters.len(), 3);
        // A disc of nothing but short titles keeps them.
        let mut shorts = Disc { titles: vec![title(1, 30, &[0]), title(2, 40, &[0])], ..Default::default() };
        tidy(&mut shorts, 120);
        assert_eq!(shorts.titles.len(), 2);
    }
}
