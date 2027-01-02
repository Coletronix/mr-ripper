//! An audio CD to tagged files, with a cue sheet and a log.
use super::{Context, WorkDir, expect_size, finish_file};
use crate::ffmpeg::{self, AudioFormat as Encoding};
use crate::job::Phase;
use crate::names;
use crate::naming::sanitize_component;
use crate::settings::{AudioFormat, CdMode};
use mrr_cdda::accuraterip::{self, Response};
use mrr_cdda::{RipMode, RipOptions, TrackOutput, TrackResult, cuesheet, wav};
use mrr_core::{Album, AudioTrack, CancelToken, CdDrive, Error, Event, EventSink, NullSink, Progress, Result, Source, Toc, TrackVerification};
use mrr_device::Drive;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Tracks as WAV files in the work folder.
struct Waves<'a> {
    work: &'a WorkDir,
    file: Option<BufWriter<File>>,
}

fn wave_name(track: u8) -> String {
    format!("{track:02}.wav")
}

impl TrackOutput for Waves<'_> {
    fn begin(&mut self, track: u8, samples: u64) -> Result<()> {
        let mut file = BufWriter::with_capacity(1 << 18, File::create(self.work.file(wave_name(track)))?);
        wav::write_header(&mut file, samples)?;
        self.file = Some(file);
        Ok(())
    }
    fn write(&mut self, pcm: &[u8]) -> Result<()> {
        self.file.as_mut().ok_or_else(|| Error::other("no track is open"))?.write_all(pcm)?;
        Ok(())
    }
    fn finish(&mut self, _: &TrackResult) -> Result<()> {
        if let Some(mut file) = self.file.take() {
            file.flush()?;
        }
        Ok(())
    }
}

/// Drives start reading a little early or late by a fixed amount per model. Without the right number a perfect rip
/// matches nobody else's.
fn read_offset(context: &Context<'_>, drive: &mut Drive, toc: &Toc, database: Option<&Response>, cancel: &CancelToken) -> Result<i32> {
    let job = context.job;
    let (vendor, model) = drive.model();
    let name = [vendor.as_str(), model.as_str()].join(" ").trim().to_owned();
    if let Some(&offset) = context.settings.drive_offsets.get(&name) {
        job.info(&format!("Read offset {offset:+} samples, from your settings"));
        return Ok(offset);
    }
    if let Some(offset) = accuraterip::known_drive_offset(&vendor, &model) {
        job.info(&format!("Read offset {offset:+} samples, known for this drive"));
        return Ok(offset);
    }
    if let Some(database) = database
        && let Some(found) = accuraterip::detect_offset(drive, toc, database, -1500..=1500, cancel)?
        && found.matching_tracks * 2 >= found.tracks_checked
    {
        job.info(&format!("Read offset {:+} samples, measured with this disc", found.offset));
        return Ok(found.offset);
    }
    job.warn(&format!("The read offset of {name} is not known, so AccurateRip may not match. It can be set under Settings."));
    Ok(0)
}

fn encoding(format: AudioFormat) -> Encoding {
    match format {
        AudioFormat::Flac => Encoding::Flac { compression: 8 },
        AudioFormat::Alac => Encoding::Alac,
        AudioFormat::Wav => Encoding::Wav,
        AudioFormat::Mp3 => Encoding::Mp3 { quality: 0 },
        AudioFormat::Aac => Encoding::Aac { bitrate_kbps: 256 },
        AudioFormat::Opus => Encoding::Opus { bitrate_kbps: 160 },
    }
}

fn tags(album: &Album, track: &AudioTrack, total: usize) -> BTreeMap<String, String> {
    let meta = album.tracks.iter().find(|m| m.number == track.number);
    let first = |options: &[&str]| options.iter().find(|s| !s.trim().is_empty()).map(|s| s.trim().to_owned()).unwrap_or_default();
    let mut tags = BTreeMap::new();
    let mut set = |key: &str, value: String| {
        if !value.is_empty() {
            tags.insert(key.to_owned(), value);
        }
    };
    set("title", names::track_title(album, track));
    set("artist", first(&[meta.map_or("", |m| &m.artist), &track.artist, &album.artist]));
    set("album", album.title.trim().to_owned());
    set("album_artist", album.artist.trim().to_owned());
    set("date", album.date.clone());
    set("genre", album.genre.clone());
    set("track", format!("{}/{total}", track.number));
    if album.disc_total > 1 {
        set("disc", format!("{}/{}", album.disc_number.max(1), album.disc_total));
    }
    set("ISRC", first(&[meta.map_or("", |m| &m.isrc), track.isrc.as_deref().unwrap_or("")]));
    set("LABEL", album.label.clone());
    set("BARCODE", album.barcode.clone());
    set("MUSICBRAINZ_ALBUMID", album.musicbrainz_release.clone());
    tags
}

pub fn run(context: &Context<'_>, picked: &[u8], album: &Album, format: AudioFormat) -> Result<()> {
    let job = context.job;
    let disc = &job.spec.disc;
    let Source::Drive(path) = context.source() else {
        return Err(Error::other("audio tracks can only be read from a drive"));
    };
    let ffmpeg = if format == AudioFormat::Wav { None } else { Some(context.tools.require_ffmpeg()?) };
    let tracks: Vec<&AudioTrack> = disc.tracks.iter().filter(|t| t.audio && picked.contains(&t.number)).collect();
    let audio_total = disc.tracks.iter().filter(|t| t.audio).count();
    let bytes: u64 = tracks.iter().map(|t| u64::from(t.sectors) * mrr_core::CD_SECTOR as u64).sum();
    job.state().steps = (0, 12);

    let reader = context.reader();
    let slot = reader.acquire(&job.cancel)?;
    job.set_phase(Phase::Reading);
    context.need_space(bytes * 2)?;
    let work = WorkDir::new(&job.spec.out_dir, job.id)?;
    job.begin_step(11);
    job.send(Event::Step { name: "Getting ready".into() });
    let mut drive = Drive::open(path)?;
    let toc = drive.toc()?;
    expect_size(disc, toc.leadout.into())?;
    let database = if context.settings.accurate_rip { accuraterip::fetch_best_effort(&toc, job) } else { None };
    if context.settings.accurate_rip && database.is_none() {
        job.info("This disc is not in the AccurateRip database");
    }
    let options = RipOptions {
        read_offset: read_offset(context, &mut drive, &toc, database.as_ref(), &job.cancel)?,
        mode: match context.settings.cd_mode {
            CdMode::Fast => RipMode::Fast,
            CdMode::Secure => RipMode::Secure,
            CdMode::Paranoid => RipMode::Paranoid,
        },
        test_and_copy: context.settings.cd_mode == CdMode::Paranoid,
        tracks: tracks.iter().map(|t| t.number).collect(),
        ..Default::default()
    };
    drive.lock_tray(true).ok();
    let ripped = mrr_cdda::rip(&mut drive, &toc, &options, &mut Waves { work: &work, file: None }, job, &job.cancel);
    drive.lock_tray(false).ok();
    drop(drive);
    let mut report = ripped?;
    if let Some(database) = &database {
        report.apply_accuraterip(&toc, database);
    }
    for track in &report.tracks {
        if track.verification == TrackVerification::Mismatch {
            job.warn(&format!("Track {} differs from every rip in AccurateRip: it may be damaged, or another pressing", track.track));
        }
        job.send(Event::TrackVerified { track: track.track, status: track.verification.clone() });
    }
    job.step_done(11, true);
    job.begin_step(1);
    let read_disc = context.release_reader(slot);

    job.send(Event::Step { name: format!("Making {} files", format.label()) });
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let written: Mutex<Vec<(u8, PathBuf)>> = Mutex::default();
    let failure: Mutex<Option<Error>> = Mutex::default();
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get()).min(8).min(tracks.len().max(1));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                while let Some(&track) = tracks.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let make = || -> Result<PathBuf> {
                        job.cancel.check()?;
                        let wave = work.file(wave_name(track.number));
                        let target = names::track_path(context.settings, &job.spec.out_dir, album, disc, track, format.extension());
                        let Some(ffmpeg) = ffmpeg else { return finish_file(&wave, &target) };
                        let part = work.file(format!("{:02}.{}", track.number, format.extension()));
                        let tags = tags(album, track, audio_total);
                        ffmpeg::encode_audio_with_progress(ffmpeg, &wave, &encoding(format), &tags, album.cover.as_deref(), &part, &NullSink, &job.cancel)?;
                        std::fs::remove_file(&wave).ok();
                        finish_file(&part, &target)
                    };
                    match make() {
                        Ok(path) => {
                            let bytes = std::fs::metadata(&path).map_or(0, |m| m.len());
                            job.send(Event::FileWritten { path: path.clone(), bytes });
                            lock(&written).push((track.number, path));
                            let done = done.fetch_add(1, Ordering::Relaxed) as u64 + 1;
                            job.send(Event::Progress(Progress { done, total: tracks.len() as u64, ..Default::default() }));
                        }
                        Err(error) => {
                            lock(&failure).get_or_insert(error);
                            return;
                        }
                    }
                }
            });
        }
    });
    if let Some(error) = failure.into_inner().unwrap_or_else(|e| e.into_inner()) {
        return Err(error);
    }
    let mut written = written.into_inner().unwrap_or_else(|e| e.into_inner());
    written.sort_by_key(|(number, _)| *number);
    extras(context, &work, album, &tracks, &written, &toc, &mrr_cdda::log::format(&report, &toc, Some(album), database.as_ref()));

    let bad: u32 = report.tracks.iter().map(|t| t.bad_sectors).sum();
    if bad > 0 {
        let damaged = report.tracks.iter().filter(|t| t.bad_sectors > 0).count();
        return Err(Error::Partial(format!("{damaged} tracks have errors that re-reading did not fix; the files were kept. Clean the disc and rip those again.")));
    }
    context.eject_if_wanted(read_disc);
    Ok(())
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The cue sheet, log and cover beside the tracks. Their absence never fails a rip.
fn extras(context: &Context<'_>, work: &WorkDir, album: &Album, tracks: &[&AudioTrack], written: &[(u8, PathBuf)], toc: &Toc, log: &str) {
    let job = context.job;
    let Some(folder) = written.first().and_then(|(_, path)| path.parent()) else { return };
    let together = written.iter().all(|(_, path)| path.parent() == Some(folder));
    let base = sanitize_component(if album.title.trim().is_empty() { "Audio CD" } else { album.title.trim() });
    let save = |name: String, data: &[u8]| {
        let part = work.file(&name);
        match std::fs::write(&part, data).map_err(Error::from).and_then(|()| finish_file(&part, &folder.join(&name))) {
            Ok(path) => job.send(Event::FileWritten { path, bytes: data.len() as u64 }),
            Err(error) => job.warn(&format!("{name}: {error}")),
        }
    };
    if context.settings.write_cue && together {
        let names: Vec<String> = written.iter().filter_map(|(_, p)| p.file_name().map(|n| n.to_string_lossy().into_owned())).collect();
        let list: Vec<AudioTrack> = tracks.iter().map(|t| (*t).clone()).collect();
        let id = accuraterip::cddb_id(toc).map(|id| format!("{id:08X}"));
        let barcode = (!album.barcode.is_empty()).then_some(album.barcode.as_str());
        let cue = cuesheet::per_track(Some(album), &list, &names, "WAVE", cuesheet::GapMode::default(), barcode, id.as_deref());
        save(format!("{base}.cue"), cue.as_bytes());
    }
    if context.settings.write_log {
        save(format!("{base}.log"), log.as_bytes());
    }
    if let Some(cover) = &album.cover
        && together
    {
        let name = if cover.starts_with(b"\x89PNG") { "cover.png" } else { "cover.jpg" };
        if !folder.join(name).exists() {
            save(name.into(), cover);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mrr_core::TrackMeta;

    #[test]
    fn a_track_artist_beats_the_album_artist() {
        let album = Album {
            artist: "Various".into(),
            title: "Mix".into(),
            disc_total: 1,
            tracks: vec![TrackMeta { number: 2, artist: "Someone".into(), title: "Song".into(), ..Default::default() }],
            ..Default::default()
        };
        let tags = tags(&album, &AudioTrack { number: 2, ..Default::default() }, 9);
        assert_eq!(tags["artist"], "Someone");
        assert_eq!(tags["album_artist"], "Various");
        assert_eq!(tags["track"], "2/9");
        assert!(!tags.contains_key("disc") && !tags.contains_key("genre"));
    }
}
