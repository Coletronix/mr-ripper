//! Titles to video files: read each one whole, then mux or encode it while the next is read.
use super::{Folder, Context, Meter, WorkDir, finish_file, open, scan::MAKEMKV_MIN_SECONDS};
use crate::ffmpeg::{self, AudioTranscode, Chapter, EncoderBackend, HdrMetadata, MuxJob, StreamSpec, VideoCodec, VideoPreset, VobSubInput};
use crate::job::{Job, Phase, TitlePick};
use crate::probe::{self, Found};
use crate::settings::{Settings, VideoFormat};
use crate::tools::Tool;
use mrr_bluray::{BdScan, ClipSource};
use mrr_core::{DiscKind, Error, Event, EventSink, Progress, Result, SECTOR, SectorReader, Stream, StreamKind, Title};
use mrr_dvd::{DvdScan, SubpictureInfo, SubtitleSink, VobSubWriter};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;

/// A title that has been read from the disc and waits to be written out.
struct Raw<'a> {
    pick: &'a TitlePick,
    title: &'a Title,
    file: PathBuf,
    /// DVD subtitles, which travel in files of their own.
    subtitles: Vec<VobSubInput>,
    /// Written by MakeMKV: already Matroska, holding these streams in this order.
    matroska: Option<Vec<Stream>>,
}

enum Backend {
    Dvd { scan: Box<DvdScan>, sectors: Box<dyn SectorReader> },
    BluRay { scan: Box<BdScan>, clips: Box<dyn ClipSource> },
    MakeMkv,
}

/// Keeps every picked subtitle of a DVD title in its own VobSub pair.
struct Subtitles(Vec<(u32, VobSubWriter)>);

impl SubtitleSink for Subtitles {
    fn init(&mut self, tracks: &[SubpictureInfo]) -> Result<()> {
        self.0.iter_mut().try_for_each(|(_, w)| w.init(tracks))
    }
    fn push_pack(&mut self, substream_id: u8, pts_90k: Option<u64>, pack: &[u8; SECTOR]) -> Result<()> {
        self.0.iter_mut().try_for_each(|(_, w)| w.push_pack(substream_id, pts_90k, pack))
    }
    fn finish(&mut self) -> Result<()> {
        self.0.iter_mut().try_for_each(|(_, w)| w.finish())
    }
}

/// MakeMKV only tells how far it is; this adds bytes, speed and the place on the disc.
struct MakeMkvProgress<'a> {
    job: &'a Job,
    title: &'a Title,
    meter: Mutex<Meter>,
    saving: AtomicBool,
}

impl EventSink for MakeMkvProgress<'_> {
    fn send(&self, event: Event) {
        match event {
            Event::Progress(p) if self.saving.load(Ordering::Relaxed) => {
                let done = (self.title.bytes as f64 * f64::from(p.fraction())) as u64;
                let lba = place(&self.title.regions, p.fraction());
                let report = self.meter.lock().unwrap_or_else(|e| e.into_inner()).tick(done, self.title.bytes, lba);
                if let Some(report) = report {
                    self.job.send(Event::Progress(report));
                }
            }
            Event::Progress(_) => {}
            Event::Step { name } if name.starts_with("Saving") => {
                if !self.saving.swap(true, Ordering::Relaxed) {
                    self.job.send(Event::Step { name: format!("Reading {}", call(self.job, self.title)) });
                }
            }
            // The caller announces the finished file, under its final name.
            Event::FileWritten { .. } => {}
            other => self.job.send(other),
        }
    }
}

fn place(regions: &[(u64, u64)], fraction: f32) -> Option<u64> {
    let total: u64 = regions.iter().map(|r| r.1 - r.0).sum();
    let mut left = (total as f64 * f64::from(fraction)) as u64;
    for &(from, to) in regions {
        if left <= to - from {
            return Some(from + left);
        }
        left -= to - from;
    }
    None
}

/// Reports a write that runs behind a read: its progress shows once the drive is done.
struct Behind<'a> {
    job: &'a Job,
    reading: &'a AtomicBool,
}

impl EventSink for Behind<'_> {
    fn send(&self, event: Event) {
        let shown = matches!(event, Event::Log { .. } | Event::FileWritten { .. } | Event::SectorIssue { .. });
        if shown || !self.reading.load(Ordering::Relaxed) {
            self.job.send(event);
        }
    }
}

/// Keeps quiet about a file that does not have its final name yet.
struct Unnamed<'a>(&'a dyn EventSink);

impl EventSink for Unnamed<'_> {
    fn send(&self, event: Event) {
        if !matches!(event, Event::FileWritten { .. }) {
            self.0.send(event);
        }
    }
}

pub fn run(context: &Context<'_>, picks: &[TitlePick], format: VideoFormat) -> Result<()> {
    let job = context.job;
    let disc = &job.spec.disc;
    if !disc.protection.readable {
        return Err(Error::Protected { what: disc.name.clone(), hint: disc.protection.hint.clone().unwrap_or_default() });
    }
    let ffmpeg = context.tools.require_ffmpeg()?;
    let ffprobe = context.tools.require_ffprobe()?;
    let titles = picks
        .iter()
        .map(|pick| disc.titles.iter().find(|t| t.id == pick.id).map(|t| (pick, t)).ok_or_else(|| Error::NotFound(format!("title {}", pick.id))))
        .collect::<Result<Vec<_>>>()?;
    let bytes: u64 = titles.iter().map(|(_, t)| t.bytes).sum();
    let largest = titles.iter().map(|(_, t)| t.bytes).max().unwrap_or(0);
    // A lossless write takes a fraction of the time the drive needs; an encode takes a few times as long.
    let (read_weight, write_weight) = if format == VideoFormat::LosslessMkv { (6, 1) } else { (1, 3) };
    job.state().steps = (0, titles.len() as u32 * (read_weight + write_weight));

    let reader = context.reader();
    let slot = reader.acquire(&job.cancel)?;
    job.set_phase(Phase::Reading);
    context.same_disc()?;
    context.need_space(bytes + largest)?;
    let work = WorkDir::new(&job.spec.out_dir, job.id)?;
    let reading = AtomicBool::new(true);
    let lost = AtomicU64::new(0);
    let mut read_disc = None;

    let failures = std::thread::scope(|scope| -> Result<Vec<String>> {
        let (sender, receiver) = mpsc::channel::<Raw<'_>>();
        let (reading, work) = (&reading, &work);
        let writer = scope.spawn(move || -> Result<Vec<String>> {
            let sink = Behind { job, reading };
            let mut failures = Vec::new();
            for raw in receiver {
                let result = write(context, work, ffmpeg, ffprobe, &raw, format, &sink);
                std::fs::remove_file(&raw.file).ok();
                match result {
                    Ok(()) => {}
                    Err(Error::Cancelled) => return Err(Error::Cancelled),
                    Err(error) => {
                        job.warn(&format!("{}: {error}", raw.title.name));
                        failures.push(format!("{}: {error}", raw.title.name));
                    }
                }
                job.step_done(write_weight, !reading.load(Ordering::Relaxed));
            }
            Ok(failures)
        });
        let read = read_all(context, work, &titles, read_weight, &sender, &lost);
        drop(sender);
        if read.is_err() {
            // What was read stays worth finishing, unless the user stopped the job.
            reading.store(false, Ordering::Relaxed);
        }
        if job.cancel.is_cancelled() {
            drop(slot);
        } else {
            job.begin_step(write_weight);
            reading.store(false, Ordering::Relaxed);
            read_disc = context.release_reader(slot);
        }
        let written = writer.join().unwrap_or_else(|_| Err(Error::other("writing stopped unexpectedly")));
        let mut failures = read?;
        failures.extend(written?);
        Ok(failures)
    })?;
    describe(context, &titles)?;
    if failures.is_empty() {
        context.eject_if_wanted(read_disc);
    }
    let lost = lost.into_inner();
    match failures.len() {
        // The same as for a CD: the files are there, but nobody should throw the disc out because of them.
        0 if lost > 0 => Err(Error::Partial(format!("{lost} sectors could not be read, so there are gaps; the files were kept. Clean the disc and rip it again."))),
        0 => Ok(()),
        _ if titles.len() == 1 => Err(Error::other(failures.into_iter().next().unwrap_or_default())),
        n if n < titles.len() => Err(Error::Partial(format!("{n} of {} titles failed. {}", titles.len(), failures[0]))),
        n => Err(Error::other(format!("All {n} titles failed. {}", failures[0]))),
    }
}

/// Adds what Jellyfin, Kodi, and Emby show about the film (`movie.nfo` + poster/artwork).
/// Runs without any login or API key for the film the rip was matched to, when films are looked up.
/// The rip is already done and valid without it, so lookup errors only emit a warning.
fn describe(context: &Context<'_>, titles: &[(&TitlePick, &Title)]) -> Result<()> {
    let job = context.job;
    let Some(database) = context.settings.film_database() else { return Ok(()) };
    let film_only = titles.len() == 1;
    let main_count = titles.iter().filter(|(_, title)| title.main).count();
    // Multi-episode TV discs have several main titles; leave single-film metadata for movies.
    if !film_only && main_count != 1 {
        return Ok(());
    }
    let Some((pick, _)) = titles.iter().find(|(_, title)| title.main || film_only) else { return Ok(()) };
    let file = job.spec.out_dir.join(&pick.file_stem);
    let Some(folder) = file.parent().filter(|folder| folder.is_dir()) else { return Ok(()) };
    // A folder of the film's own ("Film (2001)/Film (2001) - DVD.mkv") takes movie.nfo and folder.jpg. Any folder
    // others may share, such as the library's top or "Films/", gets names of the file's own instead, so that the next
    // film there does not show this one's details and poster.
    let file_name = file.file_name().map(|n| n.to_string_lossy().into_owned());
    let own_folder = folder != job.spec.out_dir
        && matches!((folder.file_name(), &file_name), (Some(dir), Some(name)) if name.starts_with(&*dir.to_string_lossy()));
    let flat_stem = file_name.filter(|_| !own_folder);

    let film = match &job.spec.film {
        Some(film) if film.has_details() || film.poster.is_some() => (**film).clone(),
        Some(film) if film.tmdb > 0 => {
            job.send(Event::Step { name: "Getting the film's details and poster".into() });
            database.film(film.tmdb).unwrap_or_else(|_| (**film).clone())
        }
        Some(film) => (**film).clone(),
        // Nobody said which film this is: the app and the command line look it up before the rip and leave it out
        // when in doubt or when the disc holds episodes. Guessing from the disc's name here would label those anyway.
        None => return Ok(()),
    };

    job.send(Event::Step { name: "Saving the film's details and poster".into() });
    match crate::library::describe_named(&database, &film, folder, flat_stem.as_deref(), &job.cancel) {
        Ok((written, trouble)) => {
            for path in written {
                let bytes = std::fs::metadata(&path).map_or(0, |m| m.len());
                job.send(Event::FileWritten { path, bytes });
            }
            trouble.iter().for_each(|reason| job.warn(reason));
            Ok(())
        }
        Err(Error::Cancelled) => Err(Error::Cancelled),
        Err(error) => {
            job.warn(&format!("The film's details were not saved: {error}"));
            Ok(())
        }
    }
}

fn read_all<'a>(
    context: &Context<'_>, work: &WorkDir, titles: &[(&'a TitlePick, &'a Title)], weight: u32, sender: &mpsc::Sender<Raw<'a>>, lost: &AtomicU64,
) -> Result<Vec<String>> {
    let job = context.job;
    let disc = &job.spec.disc;
    let mut backend = match (disc.engine.as_str(), disc.kind) {
        ("makemkv", _) => Backend::MakeMkv,
        (_, DiscKind::Dvd) => {
            let scan = mrr_dvd::scan(&mut *open::files(context.source())?)?;
            let css = disc.protection.schemes.iter().any(|s| s == "CSS");
            Backend::Dvd { sectors: open::dvd(context.source(), &scan, css)?, scan: Box::new(scan) }
        }
        (engine, _) => {
            let scan = mrr_bluray::scan(&mut *open::files(context.source())?)?;
            Backend::BluRay { clips: open::blu_ray(context.source(), &scan, engine)?, scan: Box::new(scan) }
        }
    };
    let mut failures = Vec::new();
    for (order, &(pick, title)) in titles.iter().enumerate() {
        job.cancel.check()?;
        job.begin_step(weight);
        job.send(Event::Step { name: format!("Reading {}", call(job, title)) });
        match read(context, work, &mut backend, order, pick, title, lost) {
            Ok(raw) => {
                // The writer only goes away when it was cancelled, which the next check notices.
                sender.send(raw).ok();
            }
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(error @ (Error::Protected { .. } | Error::MissingTool { .. } | Error::NoDisc)) => return Err(error),
            // There will be none for the next title either.
            Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::StorageFull => return Err(Error::Io(error)),
            Err(error) => {
                job.warn(&format!("{}: {error}", title.name));
                failures.push(format!("{}: {error}", title.name));
            }
        }
        job.step_done(weight, true);
    }
    Ok(failures)
}

fn read<'a>(context: &Context<'_>, work: &WorkDir, backend: &mut Backend, order: usize, pick: &'a TitlePick, title: &'a Title, lost: &AtomicU64) -> Result<Raw<'a>> {
    let job = context.job;
    let mut raw = Raw { pick, title, file: PathBuf::new(), subtitles: Vec::new(), matroska: None };
    match backend {
        Backend::Dvd { scan, sectors } => {
            raw.file = work.file(format!("{order}.mpg"));
            let mut subtitles = Subtitles(Vec::new());
            for stream in title.streams.iter().filter(|s| s.kind == StreamKind::Subtitle && pick.streams.contains(&s.index)) {
                let base = format!("{order}-{}", stream.index);
                let id = u8::try_from(stream.id).map_err(|_| Error::malformed("subtitle id"))?;
                subtitles.0.push((stream.index, VobSubWriter::single_stream(work.file(format!("{base}.idx")), work.file(format!("{base}.sub")), id)?));
            }
            let mut out = BufWriter::with_capacity(1 << 20, File::create(&raw.file)?);
            let stats = scan.copy_title(title.id, &mut **sectors, &mut out, Some(&mut subtitles), job, &job.cancel)?;
            out.flush()?;
            lost.fetch_add(stats.bad_sectors, Ordering::Relaxed);
            if stats.bad_sectors > 0 {
                job.warn(&format!("{} sectors of {} could not be read", stats.bad_sectors, title.name));
            }
            if stats.dropped_sectors > 0 {
                job.warn(&format!(
                    "{} sectors of {} hold no video and were left out. Some discs have them on purpose; in an image or backup they can also be sectors that could not be read when it was made",
                    stats.dropped_sectors, title.name
                ));
            }
            for (index, writer) in &subtitles.0 {
                let Some(stream) = title.streams.iter().find(|s| s.index == *index) else { continue };
                if writer.entry_count() == 0 {
                    job.info(&format!("{} subtitles are empty in {}; left out", mrr_core::lang::name(&stream.language), title.name));
                    continue;
                }
                raw.subtitles.push(VobSubInput {
                    idx_path: writer.idx_path().to_owned(),
                    language: stream.language.clone(),
                    title: (!stream.note.is_empty()).then(|| stream.note.clone()),
                    default: false,
                    forced: stream.forced,
                });
            }
        }
        Backend::BluRay { scan, clips } => {
            raw.file = work.file(format!("{order}.ts"));
            let mut out = BufWriter::with_capacity(1 << 20, File::create(&raw.file)?);
            scan.copy_title(title.id, &mut **clips, &mut out, job, &job.cancel)?;
            out.flush()?;
        }
        Backend::MakeMkv => {
            let cores = title.streams.iter().any(|s| s.kind == StreamKind::Audio && s.derived && pick.streams.contains(&s.index));
            let selection = if cores { "+sel:all" } else { "+sel:all,-sel:core" };
            let profile = work.file("tracks.mmcp.xml");
            std::fs::write(&profile, include_str!("../../assets/tracks.mmcp.xml").replace("SELECTION", selection))?;
            let sink = MakeMkvProgress { job, title, meter: Mutex::new(Meter::new()), saving: AtomicBool::new(false) };
            let tool = context.tools.require_makemkvcon()?;
            raw.file = crate::makemkv::rip_title_with_min_length(
                tool, context.source(), title.id, Some(MAKEMKV_MIN_SECONDS), Some(&profile), &work.path, &sink, &job.cancel,
            )?;
            raw.matroska = Some(title.streams.iter().filter(|s| cores || !(s.kind == StreamKind::Audio && s.derived)).cloned().collect());
        }
    }
    Ok(raw)
}

/// Pairs what was expected in a MakeMKV file with what is there. A forced subtitle track that turned out empty is
/// missing from the file, so the lists can differ in length.
fn align<'s>(expected: &'s [Stream], found: &[Found]) -> Vec<(&'s Stream, u32)> {
    let mut pairs = Vec::new();
    let mut at = 0;
    for (index, stream) in expected.iter().enumerate() {
        let Some(candidate) = found.get(at) else { break };
        let surplus = expected.len() - index > found.len() - at;
        let droppable = stream.derived && stream.kind == StreamKind::Subtitle;
        let wrong = candidate.kind != stream.kind || (candidate.language != stream.language && !candidate.language.is_empty());
        if surplus && droppable && (wrong || !candidate.forced) {
            continue;
        }
        if candidate.kind == stream.kind {
            pairs.push((stream, candidate.index));
        }
        at += 1;
    }
    pairs
}

fn same_codec(label: &str, name: &str) -> bool {
    let label = label.to_lowercase();
    match name {
        "truehd" => label.contains("truehd"),
        "ac3" => label == "ac-3",
        "eac3" => label.starts_with("e-ac-3"),
        "dts" => label.starts_with("dts"),
        _ => true,
    }
}

/// Finds a disc stream in the file our own readers wrote. A TrueHD track and its AC-3 core share an id.
fn locate(stream: &Stream, found: &[Found]) -> Option<u32> {
    let same: Vec<&Found> = found
        .iter()
        // Program stream ids below 0x100 are private substreams; the others are stream ids, which ffprobe puts after 0x100.
        .filter(|f| f.kind == stream.kind && f.id.is_some_and(|id| id == stream.id || (stream.id >= 0xC0 && stream.id < 0x100 && id == stream.id + 0x100)))
        .collect();
    same.iter().find(|f| same_codec(&stream.codec, &f.codec)).or(same.first()).map(|f| f.index)
}

/// What to call a title while working on it: the only film on a disc needs no playlist number.
fn call<'a>(job: &Job, title: &'a Title) -> &'a str {
    let main = job.spec.disc.titles.iter().filter(|t| t.main && t.duplicate_of.is_none()).count();
    if title.main && main == 1 { "the film" } else { &title.name }
}

/// A name for players to show. A Blu-ray's own lists only say "more than stereo", so the file is asked for the rest.
fn track_name(stream: &Stream, found: Option<&Found>) -> Option<String> {
    let layout = found.map(Found::layout).filter(|l| !l.is_empty()).unwrap_or(&stream.layout);
    let objects = found.map_or("", |f| f.objects);
    let objects = if stream.codec.contains(objects) { "" } else { objects };
    let name = match stream.kind {
        _ if !stream.note.is_empty() => stream.note.clone(),
        StreamKind::Audio if stream.commentary => "Commentary".to_owned(),
        StreamKind::Audio => [&stream.codec, objects, layout].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" "),
        StreamKind::Subtitle if stream.forced => "Forced".to_owned(),
        _ => String::new(),
    };
    (!name.is_empty()).then_some(name)
}

fn write(context: &Context<'_>, work: &WorkDir, ffmpeg: &Tool, ffprobe: &Tool, raw: &Raw<'_>, format: VideoFormat, sink: &dyn EventSink) -> Result<()> {
    let job = context.job;
    let cancel = &job.cancel;
    cancel.check()?;
    let mut name = job.spec.out_dir.join(&raw.pick.file_stem).into_os_string();
    name.push(".");
    name.push(format.extension());
    let target = PathBuf::from(name);
    let finish = |made: &Path| -> Result<()> {
        let _folder = Folder::of(&target)?;
        let path = finish_file(made, &target)?;
        let bytes = std::fs::metadata(&path)?.len();
        sink.send(Event::FileWritten { path, bytes });
        Ok(())
    };
    let found = probe::streams(ffprobe, &raw.file, cancel)?;

    let pairs: Vec<(&Stream, u32)> = match &raw.matroska {
        Some(expected) => {
            let pairs = align(expected, &found);
            let picked: Vec<_> = pairs.iter().copied().filter(|(s, _)| raw.pick.streams.contains(&s.index)).collect();
            if format == VideoFormat::LosslessMkv && picked.len() == found.len() {
                return finish(&raw.file);
            }
            picked
        }
        None => raw
            .title
            .streams
            .iter()
            .filter(|s| raw.pick.streams.contains(&s.index))
            .filter(|s| !(context.job.spec.disc.kind == DiscKind::Dvd && s.kind == StreamKind::Subtitle))
            .filter_map(|stream| {
                let index = locate(stream, &found);
                if index.is_none() {
                    sink.info(&format!(
                        "{} {} is announced on the disc but not part of {}; left out",
                        mrr_core::lang::name(&stream.language),
                        stream.codec,
                        raw.title.name
                    ));
                }
                index.map(|i| (stream, i))
            })
            .collect(),
    };
    if !pairs.iter().any(|(s, _)| s.kind == StreamKind::Video) && raw.title.streams.iter().any(|s| s.kind == StreamKind::Video && raw.pick.streams.contains(&s.index)) {
        return Err(Error::malformed("no picture was found in what was read"));
    }
    let first_audio = pairs.iter().find(|(s, _)| s.kind == StreamKind::Audio).map(|(s, _)| s.index);
    let video = found.iter().find(|f| f.kind == StreamKind::Video);
    let hdr = video.is_some_and(|v| v.transfer == "smpte2084" || v.transfer == "arib-std-b67");
    // Made among the unfinished work: two discs of one name can be written at the same time.
    let output = work.file(format!("title-{}.{}", raw.title.id, format.extension()));
    let mux = MuxJob {
        input: raw.file.clone(),
        vobsubs: raw.subtitles.clone(),
        // A Matroska input brings its own chapters.
        chapters: if raw.matroska.is_some() {
            Vec::new()
        } else {
            raw.title.chapters.iter().map(|&start| Chapter { start, end: None, title: None }).collect()
        },
        streams: pairs
            .iter()
            .map(|(s, index)| StreamSpec {
                index: *index,
                kind: s.kind,
                map: None,
                // MakeMKV has already turned disc LPCM into the plain kind.
                codec: if raw.matroska.is_some() && s.codec == "LPCM" { "PCM".into() } else { s.codec.clone() },
                bits: s.bits,
                language: s.language.clone(),
                default: Some(s.index) == first_audio || s.kind == StreamKind::Video,
                forced: s.forced,
                commentary: s.commentary,
                title: track_name(s, found.iter().find(|f| f.index == *index)),
            })
            .collect(),
        output: output.clone(),
        title: match &job.spec.film {
            Some(film) if raw.title.main => Some(film.title.clone()),
            _ => Path::new(&raw.pick.file_stem).file_name().map(|n| n.to_string_lossy().into_owned()),
        },
        duration: Some(raw.title.duration),
        genpts: raw.matroska.is_none(),
        hdr: hdr.then(|| HdrMetadata { color_trc: video.map(|v| v.transfer.clone()), ..HdrMetadata::hdr10_default() }),
        ..Default::default()
    };
    if format == VideoFormat::LosslessMkv {
        sink.send(Event::Step { name: format!("Writing {}", call(job, raw.title)) });
        ffmpeg::remux(ffmpeg, &mux, &Unnamed(sink), cancel)?;
        return finish(&output);
    }
    let preset = preset(format, context.settings, context.job.spec.disc.kind, video.is_some_and(|v| v.ten_bit));
    sink.send(Event::Step { name: "Waiting for the encoder".into() });
    let _encoder = context.resources.encoders.acquire(cancel)?;
    sink.send(Event::Step { name: format!("Encoding {}", call(job, raw.title)) });
    sink.send(Event::Progress(Progress::default()));
    ffmpeg::encode(ffmpeg, &mux, &preset, &Unnamed(sink), cancel)?;
    finish(&output)
}

fn preset(format: VideoFormat, settings: &Settings, kind: DiscKind, ten_bit: bool) -> VideoPreset {
    let (codec, quality, speed) = match format {
        VideoFormat::H264 => (VideoCodec::H264, 20, "medium"),
        VideoFormat::Av1 => (VideoCodec::Av1, 28, "6"),
        _ => (VideoCodec::Hevc, 21, "medium"),
    };
    VideoPreset {
        codec,
        backend: if settings.hardware_encoding { EncoderBackend::Auto } else { EncoderBackend::Software },
        quality: settings.video_quality.unwrap_or(quality),
        speed: speed.into(),
        ten_bit: ten_bit && codec != VideoCodec::H264,
        preserve_hdr10: true,
        deinterlace: kind == DiscKind::Dvd,
        auto_crop: kind == DiscKind::Dvd,
        audio: if format == VideoFormat::H264 { AudioTranscode::Aac { bitrate_kbps: 256 } } else { AudioTranscode::Copy },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(index: u32, kind: StreamKind, language: &str, forced: bool, derived: bool) -> Stream {
        Stream { index, kind, language: language.into(), forced, derived, ..Default::default() }
    }
    fn found(index: u32, kind: StreamKind, language: &str, forced: bool) -> Found {
        Found { index, kind, id: None, codec: String::new(), language: language.into(), forced, ten_bit: false, transfer: String::new(), channels: 0, objects: "" }
    }

    #[test]
    fn missing_forced_tracks_do_not_shift_the_rest() {
        use StreamKind::*;
        let expected = [
            stream(0, Video, "", false, false),
            stream(1, Audio, "eng", false, false),
            stream(6, Subtitle, "eng", false, false),
            stream(7, Subtitle, "eng", true, true),
            stream(8, Subtitle, "eng", false, false),
            stream(9, Subtitle, "eng", true, true),
            stream(10, Subtitle, "spa", false, false),
        ];
        let all = [
            found(0, Video, "", false),
            found(1, Audio, "eng", false),
            found(2, Subtitle, "eng", false),
            found(3, Subtitle, "eng", false),
            found(4, Subtitle, "eng", true),
            found(5, Subtitle, "spa", false),
        ];
        let pairs: Vec<(u32, u32)> = align(&expected, &all).iter().map(|(s, i)| (s.index, *i)).collect();
        assert_eq!(pairs, [(0, 0), (1, 1), (6, 2), (8, 3), (9, 4), (10, 5)]);
    }

    #[test]
    fn a_core_is_not_mistaken_for_its_track() {
        let hd = Stream { index: 1, kind: StreamKind::Audio, id: 0x1100, codec: "TrueHD Atmos".into(), ..Default::default() };
        let mut files = [found(1, StreamKind::Audio, "", false), found(2, StreamKind::Audio, "", false)];
        files[0].id = Some(0x1100);
        files[0].codec = "ac3".into();
        files[1].id = Some(0x1100);
        files[1].codec = "truehd".into();
        assert_eq!(locate(&hd, &files), Some(2));
        let mpeg = Stream { index: 0, kind: StreamKind::Audio, id: 0xC0, codec: "MP2".into(), ..Default::default() };
        files[0].id = Some(0x1C0);
        assert_eq!(locate(&mpeg, &files), Some(1));
    }

    #[test]
    fn place_follows_the_regions() {
        let regions = [(100, 200), (1000, 1300)];
        assert_eq!(place(&regions, 0.0), Some(100));
        assert_eq!(place(&regions, 0.5), Some(1100));
        assert_eq!(place(&regions, 1.0), Some(1300));
        assert_eq!(place(&[], 0.5), None);
    }

    #[test]
    fn names_say_what_the_track_really_holds() {
        let stream = Stream { kind: StreamKind::Audio, codec: "TrueHD".into(), layout: "surround".into(), ..Default::default() };
        assert_eq!(track_name(&stream, None).as_deref(), Some("TrueHD surround"));
        let real = Found { channels: 8, objects: "Atmos", ..found(1, StreamKind::Audio, "eng", false) };
        assert_eq!(track_name(&stream, Some(&real)).as_deref(), Some("TrueHD Atmos 7.1"));
        let known = Stream { codec: "TrueHD Atmos".into(), ..stream };
        assert_eq!(track_name(&known, Some(&real)).as_deref(), Some("TrueHD Atmos 7.1"));
    }
}
