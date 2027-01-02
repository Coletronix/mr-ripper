//! Mr. Ripper without a window: the same engine and settings, for scripts and servers.
use mrr_core::{CancelToken, Disc, DiscKind, Event, EventSink, LogLevel, Source, StreamKind};
use mrr_engine::events;
use mrr_engine::film::Film;
use mrr_engine::job::{Job, JobSpec, JobState, Phase, TitlePick, Work};
use mrr_engine::plugins::{self, Dispatcher, Plugins};
use mrr_engine::queue::{Queue, Resources};
use mrr_engine::session::{self, Scan};
use mrr_engine::makemkv_status;
use mrr_engine::settings::{AudioFormat, EngineChoice, GameFormat, Names, Settings, VideoFormat};
use mrr_engine::setup::{self, Elevate, Part, System, Way};
use mrr_engine::tools::Tools;
use mrr_engine::watch::{self, DriveStatus};
use mrr_engine::{backups, icon, names, picks};
use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

const HELP: &str = "\
mrrip - rip DVDs, Blu-rays, 4K discs, audio CDs and ROM game discs

  mrrip drives                 list the drives
  mrrip scan [SOURCE]          show what is on a disc (--json for programs)
  mrrip rip [SOURCE]           rip the film, every episode, the album, or the game
  mrrip iso [SOURCE]           copy the entire disc to a verified .iso image
  mrrip backup [SOURCE]        copy the whole disc, to rip from later
  mrrip backups                list those copies; rip one with: mrrip rip PATH
  mrrip eject [DRIVE]          open the tray
  mrrip tools                  show which helper programs were found, and MakeMKV's licence
  mrrip setup [PART]           install a missing one: ffmpeg libdvdcss makemkv java
  mrrip register KEY           give MakeMKV your key
  mrrip plugins                list the plugins, and which are on
  mrrip plugins test NAME      send a test message through one
  mrrip repair-icons FOLDER    look for game rips whose icon.ico is a whole program, made by older
                               versions; with --write, put the real icon there and keep the old file
  mrrip check-4k               ask MakeMKV whether the drives read 4K discs

SOURCE is a drive, a disc image or a folder; the first drive when left out.

  -o, --out DIR                where files go
  -t, --title N[,N]            rip these titles (or CD tracks)
  -f, --format NAME            mkv hevc h264 av1, flac alac wav mp3 aac opus, or bundle iso
      --name TEXT              the film's, show's, or game's name for file names
      --year YEAR
      --jellyfin               name films the way Jellyfin likes: Film (2018) - DVD.mkv
                               (movie.nfo, poster, backdrop, landscape and logo are fetched
                               automatically via TMDB; set TMDB_KEY to use your own key)
      --tmdb NUMBER            which film it is, by its number at themoviedb.org
      --engine NAME            auto native makemkv
      --offline                do not look anything up online
      --json                   machine-readable scan
      --write                  let repair-icons change files
  -y, --yes                    do not ask before installing";

#[derive(Default)]
struct Args {
    words: Vec<String>,
    out: Option<PathBuf>,
    picks: Vec<u32>,
    format: Option<String>,
    name: Option<String>,
    year: String,
    engine: Option<String>,
    offline: bool,
    jellyfin: bool,
    tmdb: Option<u64>,
    json: bool,
    write: bool,
    yes: bool,
}

fn args() -> Result<Args, String> {
    let mut parsed = Args::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "-o" | "--out" => parsed.out = Some(value()?.into()),
            "-t" | "--title" | "--track" => {
                parsed.picks = value()?.split(',').map(|n| n.trim().parse().map_err(|_| format!("{n} is not a number"))).collect::<Result<_, _>>()?;
            }
            "-f" | "--format" => parsed.format = Some(value()?.to_lowercase()),
            "--name" => parsed.name = Some(value()?),
            "--year" => parsed.year = value()?,
            "--engine" => parsed.engine = Some(value()?),
            "--tmdb" => parsed.tmdb = Some(value()?.parse().map_err(|_| "--tmdb needs a number".to_owned())?),
            "--jellyfin" => parsed.jellyfin = true,
            "--offline" => parsed.offline = true,
            "--json" => parsed.json = true,
            "--write" => parsed.write = true,
            "-y" | "--yes" => parsed.yes = true,
            "-h" | "--help" | "help" => {
                println!("{HELP}");
                std::process::exit(0);
            }
            "-V" | "--version" => {
                println!("mrrip {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            other if other.starts_with('-') => return Err(format!("unknown option {other}")),
            _ => parsed.words.push(arg),
        }
    }
    Ok(parsed)
}

const PARTS: [Part; 4] = [Part::Ffmpeg, Part::DvdCss, Part::MakeMkv, Part::Java];

fn print_way(way: &Way) {
    match way {
        Way::Install { from, commands, .. } => {
            println!("  From {from}:");
            for command in commands {
                println!("  {command}");
            }
        }
        Way::Page { url, steps, .. } => println!("  {url}\n  {steps}"),
    }
}

fn agreed() -> Result<bool, String> {
    print!("Run this? [y/N] ");
    std::io::stdout().flush().ok();
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer).map_err(|e| e.to_string())?;
    Ok(answer.trim().eq_ignore_ascii_case("y") || answer.trim().eq_ignore_ascii_case("yes"))
}

fn drives() -> Vec<DriveStatus> {
    watch::look(&Resources::default())
}

fn source(word: Option<&String>) -> Result<Source, String> {
    match word {
        None => drives().first().map(|d| Source::Drive(d.path.clone())).ok_or("no optical drive was found".into()),
        Some(word) => Ok(Source::guess(word)),
    }
}

fn clock(time: Duration) -> String {
    let s = time.as_secs();
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

fn size(bytes: u64) -> String {
    if bytes < 1_000 {
        format!("{bytes} B")
    } else if bytes < 1_000_000 {
        format!("{:.1} kB", bytes as f64 / 1e3)
    } else if bytes < 1_000_000_000 {
        format!("{:.1} MB", bytes as f64 / 1e6)
    } else {
        format!("{:.1} GB", bytes as f64 / 1e9)
    }
}

fn print_scan(scan: &Scan) {
    let disc = &scan.disc;
    println!("{}: {}  ({}, {})", disc.kind.label(), if disc.name.is_empty() { &disc.label } else { &disc.name }, size(disc.bytes), disc.engine);
    if !disc.protection.schemes.is_empty() {
        println!("Protection: {}{}", disc.protection.schemes.join(", "), if disc.protection.readable { "" } else { " (cannot be read)" });
    }
    if let Some(hint) = &disc.protection.hint {
        println!("{hint}");
    }
    for title in &disc.titles {
        let mark = if title.main { '*' } else { ' ' };
        println!("{mark} {:>3}  {}  {:>6.2} GB  {:>2} chapters  {}  {}", title.id, clock(title.duration), title.bytes as f64 / 1e9, title.chapters.len(), title.origin, title.reason);
        if title.duplicate_of.is_some() {
            println!("       same as title {}", title.duplicate_of.unwrap_or_default());
            continue;
        }
        for s in &title.streams {
            let language = mrr_core::lang::name(&s.language);
            let line = match s.kind {
                StreamKind::Video => format!("video     {} {}x{} {:.3} fps {}", s.codec, s.width, s.height, s.frame_rate, s.hdr),
                StreamKind::Audio => format!("audio     {language}, {} {}", s.codec, s.layout),
                StreamKind::Subtitle => format!("subtitle  {language}, {}{}", s.codec, if s.forced { ", forced" } else { "" }),
            };
            println!("{}", format!("       {:>2} {} {}", s.index, line.trim_end(), s.note).trim_end());
        }
    }
    if disc.kind == DiscKind::Game
        && let Some(game) = &disc.game
    {
        println!("Platform: {}  ({} files)", game.platform.label(), game.files);
        if !game.volume_label.is_empty() {
            println!("Volume:   {}", game.volume_label);
        }
        if let Some(installer) = &game.installer {
            println!("Setup:    {installer}");
        }
        if let Some(autorun) = &game.autorun {
            println!("Autorun:  {autorun}");
        }
        if let Some(exe) = &game.executable {
            println!("Program:  {exe}");
        }
        if !game.win_compat.is_empty() {
            println!("Compat:   {}", game.win_compat);
        }
        println!("Playable: {}", game.platform.runtime_hint());
    }
    if disc.kind == DiscKind::AudioCd {
        if let Some(album) = scan.albums.first() {
            let year = if album.date.is_empty() { String::new() } else { format!(" ({})", album.date) };
            println!("{} - {}{year}", album.artist, album.title);
        }
        for track in &disc.tracks {
            println!("  {:>2}  {}  {}", track.number, clock(track.duration()), if track.audio { &track.title } else { "(data)" });
        }
    }
}

/// Prints what the engine logs, and a progress line when someone is watching.
fn follow(job: &Job) -> Phase {
    let live = std::io::stderr().is_terminal();
    let (mut lines, mut step) = (0, String::new());
    loop {
        let (phase, log, now, line) = {
            let state: &JobState = &job.state();
            let log: Vec<_> = state.log.iter().skip(lines).cloned().collect();
            let speed = state.progress.bytes_per_second / 1e6;
            let left = state.step_remaining().map(|t| format!(", {} left", clock(t))).unwrap_or_default();
            let line = format!("{:>5.1}%  {}  {speed:.1} MB/s{left}", state.fraction() * 100.0, state.step);
            (state.phase.clone(), log, state.step.clone(), line)
        };
        lines += log.len();
        for (level, message) in log {
            if live {
                eprint!("\r\x1b[K");
            }
            eprintln!("{}{message}", match level { LogLevel::Warning => "warning: ", LogLevel::Error => "error: ", _ => "" });
        }
        if phase.is_over() {
            if live {
                eprint!("\r\x1b[K");
            }
            return phase;
        }
        if live {
            eprint!("\r\x1b[K{line}");
            std::io::stderr().flush().ok();
        } else if now != step {
            step = now;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn job(args: &Args, settings: &mut Settings, scan: &Scan, source: Source) -> Result<JobSpec, String> {
    let disc = &scan.disc;
    let game = disc.kind == DiscKind::Game;
    let film = if args.words[0] == "rip" && !game { film(args, settings, disc)? } else { None };
    let named = film.as_ref().map(|film| (film.title.clone(), film.year().to_owned()));
    let (name, year) = named.unwrap_or_else(|| (args.name.clone().unwrap_or_else(|| disc.name.clone()), args.year.clone()));
    let audio = disc.kind == DiscKind::AudioCd;
    let backup = args.words[0] == "backup";
    let iso = args.words[0] == "iso";
    let usual = if backup || iso {
        &settings.backup_dir
    } else if audio {
        &settings.music_dir
    } else if game {
        &settings.games_dir
    } else {
        &settings.video_dir
    };
    let out_dir = args.out.clone().unwrap_or_else(|| usual.clone());
    let unknown = |name: &str| format!("{name} is not a format for this disc");
    let work = if iso {
        Work::Iso { name: names::with_year(&name, &year) }
    } else if backup {
        Work::Backup
    } else if game {
        if let Some(name) = &args.format {
            settings.game_format = match name.as_str() {
                "bundle" | "playable" | "full" => GameFormat::PlayableBundle,
                "iso" | "image" => GameFormat::IsoWithLaunchers,
                _ => return Err(unknown(name)),
            };
        }
        Work::Game { format: settings.game_format, name: name.clone() }
    } else if audio {
        if let Some(name) = &args.format {
            settings.audio_format = AudioFormat::ALL.into_iter().find(|f| f.label().to_lowercase().starts_with(name.as_str())).ok_or(unknown(name))?;
        }
        let tracks = disc.tracks.iter().filter(|t| t.audio && (args.picks.is_empty() || args.picks.contains(&u32::from(t.number)))).map(|t| t.number);
        Work::Audio { tracks: tracks.collect(), album: scan.albums.first().cloned().unwrap_or_default(), format: settings.audio_format }
    } else {
        if let Some(name) = &args.format {
            settings.video_format = match name.as_str() {
                "mkv" | "lossless" => VideoFormat::LosslessMkv,
                "hevc" | "h265" => VideoFormat::Hevc,
                "h264" | "mp4" => VideoFormat::H264,
                "av1" => VideoFormat::Av1,
                _ => return Err(unknown(name)),
            };
        }
        let ids = if args.picks.is_empty() { picks::default_titles(disc) } else { args.picks.clone() };
        let titles: Vec<_> = disc.titles.iter().filter(|t| ids.contains(&t.id)).collect();
        if titles.is_empty() {
            return Err("no such title on this disc".into());
        }
        let stems = names::video_stems(settings, disc, &titles, &name, &year);
        let picks = titles.iter().zip(stems).map(|(title, file_stem)| TitlePick { id: title.id, streams: picks::default_streams(title, settings), file_stem });
        Work::Video { titles: picks.collect(), format: settings.video_format }
    };
    let mut disc = disc.clone();
    if !audio {
        disc.name = names::with_year(&name, &year);
    }
    Ok(JobSpec { source, disc, work, out_dir, film: film.map(Box::new) })
}

/// The film on the disc, for Jellyfin.
fn film(args: &Args, settings: &Settings, disc: &Disc) -> Result<Option<Film>, String> {
    let Some(database) = settings.film_database() else { return Ok(None) };
    if let Some(id) = args.tmdb {
        return database.film(id).map(Some).map_err(|e| e.to_string());
    }
    let films = disc.titles.iter().filter(|t| t.main && t.duplicate_of.is_none()).count();
    let Some(title) = disc.main_title().filter(|_| films == 1) else { return Ok(None) };
    match database.identify(args.name.as_deref().unwrap_or(&disc.name), &args.year, title.duration) {
        Ok((_, Some(film))) => {
            eprintln!("This is {}", names::with_year(&film.title, film.year()));
            Ok(Some(film))
        }
        Ok((found, None)) => {
            eprintln!("warning: not sure which film this is, so Jellyfin will go by its name; say which with --tmdb NUMBER");
            for candidate in found.iter().take(8) {
                eprintln!("  {:>8}  {}", candidate.tmdb, names::with_year(&candidate.title, &candidate.year));
            }
            Ok(None)
        }
        Err(error) => {
            eprintln!("warning: {error}");
            Ok(None)
        }
    }
}

/// Lists the plugins, or tries one. They are set up in the window; both use the same settings.
fn plugins(args: &Args, settings: &Settings) -> Result<(), String> {
    let plugins = Plugins::load(&plugins::folder());
    if args.words.get(1).is_none() {
        for plugin in &plugins.list {
            let on = settings.plugins.get(&plugin.id).is_some_and(|choices| plugin.is_on(choices));
            println!("{:<12} {:<4} {}", plugin.id, if on { "on" } else { "off" }, plugin.manifest.about);
        }
        for broken in &plugins.broken {
            println!("{}: {}", broken.path.display(), broken.reason);
        }
        println!("\nAdded plugins go into {}", plugins::folder().display());
        return Ok(());
    }
    let (Some("test"), Some(name)) = (args.words.get(1).map(String::as_str), args.words.get(2)) else { return Err("try mrrip plugins test NAME".into()) };
    let plugin = plugins.get(name).ok_or(format!("there is no plugin called {name}"))?;
    let choices = settings.plugins.get(name).filter(|c| !c.uses.is_empty()).ok_or("set it up in the window first")?;
    if !plugin.is_allowed(choices) {
        return Err("allow it in the window first".into());
    }
    let dispatcher = Dispatcher::new(Arc::new(|| {}));
    let cancel = CancelToken::new();
    let stop = cancel.clone();
    ctrlc::set_handler(move || stop.cancel()).map_err(|e| e.to_string())?;
    for (index, chosen) in choices.uses.iter().enumerate() {
        dispatcher.test(plugin, index, chosen);
    }
    dispatcher.finish(Duration::MAX, &cancel);
    for index in 0..choices.uses.len() {
        match dispatcher.outcome(name, index).and_then(|outcome| outcome.result) {
            Some(Ok(())) => println!("It worked"),
            Some(Err(reason)) => return Err(reason),
            None => return Err("it did not finish".into()),
        }
    }
    Ok(())
}

/// Shows, and with `--write` repairs, game rips that have a program where their icon should be.
fn repair_icons(args: &Args, settings: &Settings) -> Result<(), String> {
    let folder = args.words.get(1).ok_or("give the folder of a game, or the one your games are in")?;
    let broken = icon::find_broken(folder.as_ref()).map_err(|e| format!("{folder}: {e}"))?;
    if broken.is_empty() {
        println!("No game in {folder} has this problem");
        return Ok(());
    }
    let tools = if args.write { Tools::detect(&settings.tool_paths) } else { Tools::default() };
    let mut failed = 0;
    for game in &broken {
        let name = game.folder.display();
        if !game.can_be_repaired() {
            println!("{name}: icon.ico is a program without an icon; left as it is");
        } else if !args.write {
            println!("{name}: icon.ico is a program; its icon can be taken out");
        } else {
            match game.repair(tools.ffmpeg.as_ref(), &CancelToken::new()) {
                Ok(kept) => println!("{name}: repaired; the old file is now {}", kept.file_name().unwrap_or_default().to_string_lossy()),
                Err(error) => {
                    failed += 1;
                    eprintln!("{name}: {error}");
                }
            }
        }
    }
    if !args.write {
        println!("\nNothing was changed. Add --write to repair them.");
    }
    if failed > 0 { Err(format!("{failed} could not be repaired")) } else { Ok(()) }
}

fn run() -> Result<(), String> {
    let args = args()?;
    let (mut settings, trouble) = Settings::load();
    if let Some(trouble) = trouble {
        eprintln!("warning: {trouble}");
    }
    if args.offline {
        settings.online_metadata = false;
        settings.film_lookup = false;
        settings.accurate_rip = false;
    }
    if let Some(key) = std::env::var("TMDB_KEY").ok().filter(|key| !key.trim().is_empty()) {
        settings.tmdb_key = key;
    }
    if args.jellyfin {
        settings.movie_template = Names::Jellyfin.film().into();
    }
    match args.engine.as_deref() {
        None => {}
        Some("auto") => settings.engine = EngineChoice::Auto,
        Some("native") => settings.engine = EngineChoice::Native,
        Some("makemkv") => settings.engine = EngineChoice::MakeMkv,
        Some(other) => return Err(format!("{other} is not an engine")),
    }
    match args.words.first().map(String::as_str) {
        None => println!("{HELP}"),
        Some("drives") => {
            for drive in drives() {
                println!("{}  {}  {}", drive.path, drive.name, drive.tray.words());
            }
        }
        Some("backups") => {
            for folder in std::iter::once(&settings.backup_dir).chain(&settings.backup_folders) {
                match backups::find(folder) {
                    Ok(found) => {
                        for backup in found {
                            println!("{}  {}, {}  {}", names::with_year(&backup.name, &backup.year), backup.kind.label(), size(backup.bytes), backup.path.display());
                        }
                    }
                    Err(error) => eprintln!("{}: {error}", folder.display()),
                }
            }
        }
        Some("tools") => {
            let tools = Tools::detect(&settings.tool_paths);
            for (name, tool) in [
                ("ffmpeg", &tools.ffmpeg),
                ("ffprobe", &tools.ffprobe),
                ("MakeMKV", &tools.makemkvcon),
                ("Wine", &tools.wine),
                ("DOSBox", &tools.dosbox),
            ] {
                println!("{name:<10} {}", tool.as_ref().map_or("not found".into(), |t| format!("{} ({})", t.path.display(), t.version)));
            }
            for (name, found) in [("libdvdcss", tools.libdvdcss), ("libbluray", tools.libbluray), ("libaacs", tools.libaacs)] {
                println!("{name:<10} {}", if found { "found" } else { "not found" });
            }
            if let Some(status) = tools.makemkvcon.as_ref().and_then(|tool| makemkv_status::status(tool).ok()) {
                println!("\nMakeMKV's licence: {}", status.licence());
            }
            let system = System::here();
            for part in PARTS.into_iter().filter(|part| *part != Part::Java && !setup::has(*part, &tools)) {
                println!("\nTo install {}: mrrip setup {}", part.name(), part.name().to_lowercase());
                print_way(&setup::way(part, &system));
            }
        }
        Some("setup") => {
            let word = args.words.get(1).ok_or("say what to install: ffmpeg libdvdcss makemkv java")?.to_lowercase();
            let part = PARTS.into_iter().find(|part| part.name().to_lowercase() == word).ok_or(format!("{word} is not something mrrip installs"))?;
            let way = setup::way(part, &System::here());
            print_way(&way);
            let Way::Install { commands, .. } = way else { return Err("this system needs it done by hand".into()) };
            if !args.yes && !agreed()? {
                return Err("nothing was installed".into());
            }
            let cancel = CancelToken::new();
            let stop = cancel.clone();
            ctrlc::set_handler(move || stop.cancel()).map_err(|e| e.to_string())?;
            setup::install(&commands, Elevate::Sudo, &mut |step| println!("{step}"), &|line| println!("  {line}"), &cancel).map_err(|e| e.to_string())?;
            println!("{} is ready", part.name());
        }
        Some("register") => {
            let key = args.words.get(1).ok_or("give the key after register")?;
            let tools = Tools::detect(&settings.tool_paths);
            setup::register(tools.require_makemkvcon().map_err(|e| e.to_string())?, key).map_err(|e| e.to_string())?;
            println!("MakeMKV accepted the key");
        }
        Some("repair-icons") => repair_icons(&args, &settings)?,
        Some("plugins") => plugins(&args, &settings)?,
        Some("check-4k") => {
            let tools = Tools::detect(&settings.tool_paths);
            let drives = makemkv_status::drives(tools.require_makemkvcon().map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
            for drive in &drives {
                println!("{}  {}: {}", drive.device, drive.name, drive.reads_4k());
                for line in &drive.details {
                    println!("    {line}");
                }
            }
            if drives.is_empty() {
                println!("MakeMKV sees no drive");
            }
        }
        Some("eject") => {
            let Source::Drive(path) = source(args.words.get(1))? else { return Err("only a drive can be ejected".into()) };
            watch::set_tray(&path, true).map_err(|e| e.to_string())?;
        }
        Some("scan" | "rip" | "backup" | "iso") => {
            let source = source(args.words.get(1))?;
            let tools = Tools::detect(&settings.tool_paths);
            let cancel = CancelToken::new();
            let quiet = args.json;
            let sink = move |event: Event| {
                if quiet {
                    return;
                }
                match event {
                    Event::Step { name } => eprintln!("{name}"),
                    Event::Log { level: LogLevel::Warning | LogLevel::Error, message } => eprintln!("warning: {message}"),
                    _ => {}
                }
            };
            let sink: &dyn EventSink = &sink;
            let dispatcher = Dispatcher::new(Arc::new(|| {}));
            let ripping = args.words[0] != "scan";
            if ripping {
                dispatcher.configure(Plugins::load(&plugins::folder()), settings.plugins.clone());
            }
            let _last = Finish(&dispatcher, &cancel);
            let scan = session::scan(&source, &settings, &tools, sink, &cancel);
            if let Some(happening) = events::scanned(&source, &scan) {
                dispatcher.report(&happening);
            }
            let scan = scan.map_err(|e| e.to_string())?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&scan.disc).map_err(|e| e.to_string())?);
            } else {
                print_scan(&scan);
            }
            if args.words[0] == "scan" {
                return Ok(());
            }
            let spec = job(&args, &mut settings, &scan, source)?;
            let one_film = matches!(&spec.work, Work::Video { .. }) && scan.disc.titles.iter().filter(|t| t.main && t.duplicate_of.is_none()).count() == 1;
            if one_film && spec.film.is_none() && settings.film_database().is_some() {
                dispatcher.report(&events::film_unknown(&spec.source, &spec.disc.name));
            }
            let queue = Queue::new(Arc::default(), Arc::new(session::run), Arc::new(|| {})).with_reports(Arc::new({
                let dispatcher = dispatcher.clone();
                move |happening| {
                    dispatcher.report(&happening);
                }
            }));
            let job = queue.submit(spec, settings, Arc::new(tools));
            let stop = job.cancel.clone();
            // Pressed again, it also stops waiting for the plugins.
            ctrlc::set_handler({
                let (job, leave) = (job.clone(), cancel.clone());
                move || if stop.is_cancelled() || job.state().phase.is_over() { leave.cancel() } else { stop.cancel() }
            }).map_err(|e| e.to_string())?;
            let phase = follow(&job);
            let state = job.state();
            for (track, status) in &state.tracks {
                println!("Track {track:>2}: {}", status.words());
            }
            for (path, bytes) in &state.files {
                println!("{}  ({})", path.display(), size(*bytes));
            }
            match phase {
                Phase::Failed(reason) => return Err(reason),
                Phase::Cancelled => return Err("cancelled".into()),
                _ if state.lost_sectors() > 0 => println!("Made in {}, but {} sectors are missing from it", clock(state.elapsed()), state.lost_sectors()),
                _ => println!("Done in {}", clock(state.elapsed())),
            }
        }
        Some(other) => return Err(format!("{other} is not a command; try mrrip --help")),
    }
    Ok(())
}

/// Lets the plugins finish before the program ends, however it ends.
struct Finish<'a>(&'a Dispatcher, &'a CancelToken);

impl Drop for Finish<'_> {
    fn drop(&mut self) {
        if !self.0.finish(Duration::from_secs(1), self.1) {
            eprintln!("Waiting for the plugins; Ctrl+C to leave");
            if !self.0.finish(Duration::MAX, self.1) {
                eprintln!("warning: left early: a running script goes on, but events still waiting are not passed on");
            }
        }
        for (name, reason) in self.0.take_troubles() {
            eprintln!("warning: {name}: {reason}");
        }
    }
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("off")).init();
    if let Err(error) = run() {
        eprintln!("mrrip: {error}");
        std::process::exit(1);
    }
}
