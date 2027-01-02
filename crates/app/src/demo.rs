//! Made-up discs for screenshots and for trying the window without a drive (`--demo`).
use crate::setup::{Drives, Running};
use crate::state::{Folder, Lookup, Selection, State, TabState};
use mrr_core::*;
use mrr_engine::backups::Backup;
use mrr_engine::film::{Candidate, Film};
use mrr_engine::job::{Job, JobSpec, Phase, TitlePick, Work};
use mrr_engine::makemkv_status::{DriveReport, Status};
use mrr_engine::session::Scan;
use mrr_engine::settings::{AudioFormat, Names, VideoFormat};
use mrr_engine::setup::{Os, Packages, Part, System};
use mrr_engine::tools::{Tool, Tools};
use std::sync::Arc;
use std::time::Duration;

fn stream(index: u32, kind: StreamKind, codec: &str, language: &str, layout: &str) -> Stream {
    Stream { index, kind, codec: codec.into(), language: language.into(), layout: layout.into(), ..Default::default() }
}

fn title(id: u32, seconds: u64, bytes: u64, chapters: u64, region: (u64, u64)) -> Title {
    let mut video = stream(0, StreamKind::Video, "HEVC", "", "");
    (video.width, video.height, video.frame_rate, video.hdr) = (3840, 2160, 23.976, "HDR10".into());
    let mut commentary = stream(4, StreamKind::Audio, "AC-3", "eng", "Stereo");
    commentary.commentary = true;
    let mut forced = stream(7, StreamKind::Subtitle, "PGS", "eng", "");
    forced.forced = true;
    Title {
        id,
        name: format!("Title {}", id + 1),
        origin: format!("{:05}.mpls", 800 + id),
        duration: Duration::from_secs(seconds),
        bytes,
        chapters: (0..chapters).map(|c| Duration::from_secs(c * seconds / chapters)).collect(),
        streams: vec![
            video,
            stream(1, StreamKind::Audio, "TrueHD Atmos", "eng", "7.1"),
            stream(2, StreamKind::Audio, "DTS-HD MA", "fre", "5.1"),
            stream(3, StreamKind::Audio, "AC-3", "ger", "5.1"),
            commentary,
            stream(5, StreamKind::Subtitle, "PGS", "eng", ""),
            stream(6, StreamKind::Subtitle, "PGS", "fre", ""),
            forced,
        ],
        regions: vec![region],
        angles: 1,
        angle: 1,
        ..Default::default()
    }
}

pub fn fill(state: &mut State, ripping: bool) {
    let sectors = 45_000_000;
    let mut film = title(0, 7424, 71_300_000_000, 24, (2_300_000, 38_500_000));
    film.main = true;
    film.reason = "Longest title, with the most chapters and audio tracks".into();
    let mut decoy = title(1, 7424, 71_300_000_000, 24, (2_300_000, 38_500_000));
    decoy.duplicate_of = Some(0);
    let titles = vec![film, decoy, title(2, 1562, 6_100_000_000, 6, (38_600_000, 41_900_000)), title(3, 584, 2_200_000_000, 1, (42_000_000, 43_300_000))];
    let disc = Disc {
        kind: DiscKind::UltraHd,
        label: "THE_LONG_ORBIT_UHD".into(),
        name: "The Long Orbit".into(),
        bytes: sectors * 2048,
        sectors,
        protection: Protection { readable: true, ..Default::default() },
        titles,
        tracks: Vec::new(),
        game: None,
        engine: "native".into(),
    };
    let scan = Scan { disc: disc.clone(), ..Default::default() };
    let mut selection = Selection::new(&scan, &state.settings);
    selection.year = "2025".into();
    let source = Source::Drive("/dev/sr0".into());
    state.add_tab(source.clone(), "BD-RE WH14NS40".into(), "HL-DT-ST BD-RE WH14NS40".into(), TabState::Ready { scan: Box::new(scan), selection });

    let names = ["Low Tide", "Paper Lanterns", "Night Bus", "Marguerite", "The Glasshouse", "Second Winter", "Harbour Lights", "Slow Machines", "Aftermath of Rain", "Coda"];
    let mut start = 0;
    let tracks: Vec<AudioTrack> = names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let length = 14_000 + (i as u32 * 3_457) % 9_000;
            let track = AudioTrack { number: i as u8 + 1, start_lba: start, sectors: length, audio: true, title: (*name).into(), ..Default::default() };
            start += length;
            track
        })
        .collect();
    let album = Album {
        title: "Tidewater".into(),
        artist: "The Quiet Harbour".into(),
        date: "2019-03-08".into(),
        genre: "Indie Folk".into(),
        tracks: tracks.iter().map(|t| TrackMeta { number: t.number, title: t.title.clone(), ..Default::default() }).collect(),
        ..Default::default()
    };
    let cd = Disc { kind: DiscKind::AudioCd, name: "Tidewater".into(), bytes: u64::from(start) * 2352, sectors: start.into(), tracks, engine: "native".into(), protection: Protection { readable: true, ..Default::default() }, ..Default::default() };
    let scan = Scan { disc: cd.clone(), albums: vec![album.clone()], toc: None };
    let selection = Selection::new(&scan, &state.settings);
    let cd_source = Source::Drive("/dev/sr1".into());
    state.add_tab(cd_source.clone(), "DVD-RAM GH24".into(), "HL-DT-ST DVD-RAM GH24".into(), TabState::Ready { scan: Box::new(scan), selection });

    let spec = |source: &Source, disc: &Disc, work: Work| JobSpec { source: source.clone(), disc: disc.clone(), work, out_dir: "/home/me/Videos".into(), film: None };
    let demo_job = |spec: JobSpec, id: u64| Job::new(id, spec, Arc::new(|| {}));
    let done = demo_job(spec(&cd_source, &cd, Work::Audio { tracks: (1..=10).collect(), album, format: AudioFormat::Flac }), 901);
    done.set_phase(Phase::Reading);
    for track in 1..=10 {
        done.send(Event::TrackVerified { track, status: TrackVerification::AccurateRip { confidence: 57, version: 2 } });
    }
    done.set_phase(Phase::Done);
    let film = TitlePick { id: 0, streams: (0..8).collect(), file_stem: "The Long Orbit (2025)/The Long Orbit (2025)".into() };
    let running = demo_job(spec(&source, &disc, Work::Video { titles: vec![film], format: VideoFormat::LosslessMkv }), 902);
    running.state().steps = (0, 7);
    running.begin_step(6);
    running.set_phase(Phase::Reading);
    running.send(Event::Step { name: "Reading title 1".into() });
    running.send(Event::Log { level: LogLevel::Info, message: "Writing /home/me/Videos/The Long Orbit (2025)".into() });
    running.send(Event::SectorIssue { lba: 9_400_000, count: 32, recovered: true });
    running.send(Event::SectorIssue { lba: 14_200_000, count: 16, recovered: true });
    running.send(Event::Progress(Progress { done: 44_800_000_000, total: 71_300_000_000, bytes_per_second: 38_600_000.0, lba: Some(25_000_000) }));
    state.queue.adopt(done);
    if ripping {
        state.queue.adopt(running);
    }
    state.tools_ready = true;
    tools(state);
    backups(state);
}

fn backups(state: &mut State) {
    let backup = |file: &str, name: &str, year: &str, kind, bytes| Backup { path: file.into(), name: name.into(), year: year.into(), kind, bytes, made: None };
    state.settings.backup_dir = "/home/me/Videos/Disc backups".into();
    state.settings.backup_folders = vec!["/mnt/nas/Bluray Backups".into()];
    state.backups = Some(vec![
        Folder {
            path: state.settings.backup_dir.clone(),
            found: Ok(vec![
                backup("/home/me/Videos/Disc backups/Harbour Nights (1998).iso", "Harbour Nights", "1998", DiscKind::Dvd, 7_900_000_000),
                backup("/home/me/Videos/Disc backups/The Long Orbit (2025)", "The Long Orbit", "2025", DiscKind::UltraHd, 81_400_000_000),
            ]),
        },
        Folder {
            path: state.settings.backup_folders[0].clone(),
            found: Ok(vec![backup("/mnt/nas/Bluray Backups/PAPER_MOONS_D1", "Paper Moons", "", DiscKind::BluRay, 38_200_000_000)]),
        },
    ]);
}

/// A film that was looked up (`--demo --view film`), or that could be several (`--view which-film`).
pub fn film(state: &mut State, sure: bool) {
    state.settings.movie_template = Names::Jellyfin.film().into();
    let Some(TabState::Ready { selection, .. }) = state.tabs.first_mut().map(|tab| &mut tab.state) else { return };
    let candidate = |tmdb, title: &str, year: &str| Candidate { tmdb, title: title.into(), year: year.into() };
    selection.lookup = Lookup::Found(vec![candidate(1, "The Long Orbit", "2025"), candidate(2, "The Long Orbit", "1974")]);
    if sure {
        selection.film = Some(Box::new(Film { title: "The Long Orbit".into(), released: "2025-03-01".into(), ..Default::default() }));
    }
}

/// A disc that needs something first, by the name of what is wrong (`--demo --view need-makemkv`).
pub fn trouble(state: &mut State, name: &str) {
    let (need, kind, scheme) = match name {
        "need-dvd" => (Need::DvdReader, DiscKind::Dvd, "CSS"),
        "need-trial" => (Need::TrialNotStarted, DiscKind::BluRay, "AACS"),
        "need-key" => (Need::TrialOver, DiscKind::BluRay, "AACS"),
        "need-update" => (Need::MakeMkvTooOld, DiscKind::BluRay, "AACS"),
        "need-drive" => (Need::Drive4k, DiscKind::UltraHd, "AACS 2"),
        "need-java" => (Need::Java, DiscKind::BluRay, "AACS"),
        "need-access" => (Need::DriveAccess, DiscKind::BluRay, "AACS"),
        _ => (Need::MakeMkv, DiscKind::BluRay, "AACS"),
    };
    state.setup.system = System { os: Os::Linux, packages: Packages::Apt, flatpak: true, brew: None, winget: false };
    if let Some(TabState::Ready { scan, .. }) = state.tabs.first_mut().map(|tab| &mut tab.state) {
        scan.disc.kind = kind;
        scan.disc.protection = Protection { schemes: vec![scheme.into()], readable: need == Need::Java, hint: None, needs: vec![need] };
    }
    if name == "need-running" {
        state.setup.running = Some(Running { part: Part::MakeMkv, step: "Downloading MakeMKV", cancel: CancelToken::new() });
        state.setup.log = ["$ flatpak install --user flathub com.makemkv.MakeMKV", "Installing runtime/org.kde.Platform/x86_64/6.10", "Installing app/com.makemkv.MakeMKV/x86_64/stable"].map(|l| (LogLevel::Info, l.to_owned())).to_vec();
    }
    if name == "need-failed" {
        state.setup.failed = Some((Part::MakeMkv, "Downloading MakeMKV did not work.".into()));
        state.setup.log = vec![(LogLevel::Info, "error: Unable to load summary from remote flathub: Could not resolve host".into())];
    }
}

/// Names as long as discs and the internet can make them, and rips that went wrong (`--demo --view long`, `long-rips`
/// and `long-backups`; `long-game` opens a game).
pub fn long(state: &mut State, game: bool) {
    const NAME: &str = "The Extraordinarily Long and Winding Orbit of Commander Ferdinand Blumenthal-Oppenheimer: Part II, The Return to the Glasshouse at the Edge of the World (Collector’s Edition)";
    let source = Source::Iso("/home/me/long.iso".into());
    let job = |id, work: Work, phase: Phase| {
        let disc = Disc { kind: DiscKind::Dvd, name: NAME.into(), ..Default::default() };
        let job = Job::new(id, JobSpec { source: source.clone(), disc, work, out_dir: "/home/me/Videos".into(), film: None }, Arc::new(|| {}));
        job.set_phase(Phase::Reading);
        job.send(Event::SectorIssue { lba: 5_000, count: 118, recovered: false });
        job.send(Event::FileWritten { path: format!("/home/me/Videos/{NAME}/{NAME}.iso").into(), bytes: 7_900_000_000 });
        job.set_phase(phase);
        state.queue.adopt(job);
    };
    job(903, Work::Iso { name: NAME.into() }, Phase::Done);
    job(904, Work::Backup, Phase::Failed("The disc came out of the drive, or the drive stopped answering, before everything was read. Put the disc back in and rip it again.".into()));
    job(905, Work::Backup, Phase::Reading);
    for folder in state.backups.iter_mut().flatten() {
        folder.path = format!("/mnt/nas/{NAME}/Backups").into();
        folder.found.iter_mut().flatten().for_each(|backup| backup.name = NAME.into());
    }
    for tab in &mut state.tabs {
        let TabState::Ready { scan, selection } = &mut tab.state else { continue };
        selection.name = NAME.into();
        (selection.album.title, selection.album.artist, selection.album.genre) = (NAME.into(), NAME.into(), "Progressive Chamber Folk".into());
        selection.album.tracks.iter_mut().for_each(|track| track.title = NAME.into());
        for stream in scan.disc.titles.iter_mut().flat_map(|title| &mut title.streams) {
            stream.note = "Commentary by the director, two of the writers and the composer".into();
        }
        if game {
            scan.disc.kind = DiscKind::Game;
            let program = Some(format!("{NAME}/System/Setup.exe"));
            scan.disc.game = Some(GameInfo { platform: GamePlatform::WindowsPc, volume_label: "THE_LONG_ORBIT".into(), autorun: program.clone(), installer: program, files: 4_120, ..Default::default() });
        }
    }
}

pub fn tools(state: &mut State) {
    let tool = |path: &str, version: &str| Some(Tool::new(path, version));
    state.tools = Arc::new(Tools { ffmpeg: tool("/usr/bin/ffmpeg", "7.1"), ffprobe: tool("/usr/bin/ffprobe", "7.1"), makemkvcon: tool("/usr/bin/makemkvcon", "MakeMKV v2.1.0"), ..Default::default() });
    state.setup.drives = Drives::Known(vec![DriveReport {
        device: "/dev/sr0".into(),
        name: "HL-DT-ST BD-RE WH14NS40".into(),
        details: ["LibreDrive Information", "Status: Enabled", "Firmware type: Original (unpatched)"].map(str::to_owned).to_vec(),
    }]);
    state.setup.status = Some(Status { version: "v2.1.0".into(), key: "Freeware".into(), trial: "Not started".into(), ..Default::default() });
}
