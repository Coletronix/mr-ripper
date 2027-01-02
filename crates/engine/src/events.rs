//! What happens in the program that someone may want to hear about, in words and in details. Plugins pass it on.
use crate::job::{Job, JobSpec, Work};
use crate::makemkv_status::Licence;
use crate::session::Scan;
use crate::watch::{DriveStatus, TrayState};
use mrr_core::{DiscKind, Error, Need, Result, Source, TrackVerification};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Where happenings go. Called from any thread; must not block.
pub type Report = Arc<dyn Fn(Happening) + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Group {
    Rips,
    Discs,
    Attention,
}

impl Group {
    pub const ALL: [Self; 3] = [Self::Rips, Self::Discs, Self::Attention];
    pub fn label(self) -> &'static str {
        match self {
            Self::Rips => "Rips and backups",
            Self::Discs => "Discs and drives",
            Self::Attention => "Needs you",
        }
    }
}

macro_rules! events {
    ($($name:ident $id:literal $group:ident $usual:literal $label:literal $note:literal;)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum EventKind { $($name),* }
        impl EventKind {
            pub const ALL: &[Self] = &[$(Self::$name),*];
            /// The name plugins and settings know it by. Never change one.
            pub fn id(self) -> &'static str { match self { $(Self::$name => $id),* } }
            pub fn group(self) -> Group { match self { $(Self::$name => Group::$group),* } }
            /// Whether it is told about unless the user says otherwise.
            pub fn usual(self) -> bool { match self { $(Self::$name => $usual),* } }
            pub fn label(self) -> &'static str { match self { $(Self::$name => $label),* } }
            pub fn note(self) -> &'static str { match self { $(Self::$name => $note),* } }
        }
    };
}

events! {
    QueueFinished "queue.finished" Rips true "All rips are finished" "The last one in the queue ended";
    RipProblems "rip.finished_with_problems" Rips true "A rip has problems" "Files were made, but something is missing or damaged";
    RipFailed "rip.failed" Rips true "A rip failed" "";
    RipFinished "rip.finished" Rips false "A rip is finished" "Every time, without problems";
    RipQueued "rip.queued" Rips false "A rip was added to the queue" "";
    RipStarted "rip.started" Rips false "A rip started" "";
    RipProgress "rip.progress" Rips false "A rip is 25, 50 or 75% done" "";
    DiscFree "rip.disc_free" Rips false "The disc can come out" "Reading is over; writing the files may go on";
    FileWritten "rip.file_written" Rips false "A file was written" "Once for each file. Mostly for scripts";
    RipCancelled "rip.cancelled" Rips false "A rip was stopped by hand" "";
    DiscUnreadable "disc.unreadable" Discs true "A disc could not be read" "";
    DiscInserted "disc.inserted" Discs false "A disc went in" "";
    DiscReady "disc.ready" Discs false "A disc was read" "What is on it is known and it can be ripped";
    FilmIdentified "disc.film_identified" Discs false "A film was recognised" "";
    DiscRemoved "disc.removed" Discs false "A disc came out" "";
    DriveConnected "drive.connected" Discs false "A drive was connected" "";
    DriveDisconnected "drive.disconnected" Discs false "A drive was disconnected" "";
    SetupNeeded "attention.setup_needed" Attention true "Something has to be installed or set up" "For the disc in the drive";
    FilmUnknown "attention.film_unknown" Attention true "A film was not recognised" "While ripping automatically, so its name may be wrong";
    LicenceTrouble "attention.licence" Attention true "MakeMKV's licence needs a look" "It ends within a week, has ended, or MakeMKV is too old";
    LowSpace "attention.low_space" Attention true "There is not enough space for a rip" "";
}

impl EventKind {
    fn level(self) -> &'static str {
        match self {
            Self::RipFailed | Self::DiscUnreadable | Self::LowSpace => "error",
            Self::RipProblems | Self::SetupNeeded | Self::FilmUnknown | Self::LicenceTrouble => "warning",
            _ => "info",
        }
    }
}

/// Every detail a plugin can ask for by name, and what it is.
pub const DETAILS: &[(&str, &str)] = &[
    ("event", "the event's name, such as rip.finished"),
    ("title", "one line that says what happened"),
    ("message", "a sentence more about it; can be empty"),
    ("time", "when, in UTC: 2026-12-30T18:04:05Z"),
    ("computer", "this computer's name"),
    ("level", "info, warning or error"),
    ("priority", "3, or 4 when something is wrong"),
    ("color", "a colour for the level, as a number"),
    ("drive", "the drive, or the image or folder ripped from"),
    ("disc", "the disc's name"),
    ("disc_type", "DVD, Blu-ray, 4K Ultra HD, Audio CD, Game disc"),
    ("film", "the film's title, when it was recognised"),
    ("year", "the film's or album's year"),
    ("album", "the album's title"),
    ("artist", "the album's artist"),
    ("rip", "the rip's number"),
    ("kind", "rip, or backup for a copy of the whole disc, also as an ISO image; left out when a queue had both"),
    ("format", "what is made: Lossless MKV, FLAC"),
    ("folder", "the folder the files go to"),
    ("files", "the files made so far, with their paths"),
    ("file", "the file that was just written"),
    ("bytes", "the size of the files, or of the one file"),
    ("size", "the same in words: 42.1 GB"),
    ("seconds", "how long the rip took so far"),
    ("duration", "the same in words: 1 h 02 min"),
    ("percent", "25, 50 or 75"),
    ("problems", "what is wrong with a finished rip"),
    ("error", "why it failed"),
    ("finished", "how many rips of the queue went well"),
    ("with_problems", "how many finished with problems"),
    ("failed", "how many failed"),
    ("cancelled", "how many were stopped"),
];

#[derive(Clone, Debug)]
pub struct Happening {
    /// `None` for a test.
    pub kind: Option<EventKind>,
    /// Someone who hears about one of these needs no message about this as well.
    pub covered_by: Vec<EventKind>,
    pub details: Map<String, Value>,
}

impl Happening {
    pub fn new(kind: Option<EventKind>, title: impl Into<String>, message: impl Into<String>) -> Self {
        // Services turn long messages down.
        let short = |text: String| if text.chars().count() > 900 { text.chars().take(900).chain(['…']).collect() } else { text };
        let details = json!({
            "event": kind.map_or("test", EventKind::id),
            "title": short(title.into()).replace(['\n', '\r'], " "),
            "message": short(message.into()),
            "time": utc(SystemTime::now()),
            "computer": computer(),
        });
        let happening = Self { kind, covered_by: Vec::new(), details: if let Value::Object(map) = details { map } else { Map::new() } };
        happening.at_level(kind.map_or("info", EventKind::level))
    }

    /// How good or bad it is, and how that looks.
    fn at_level(self, level: &str) -> Self {
        let color = match level {
            "error" => 0xE5484D,
            "warning" => 0xF5A524,
            _ => 0x30A46C,
        };
        self.with(json!({ "level": level, "priority": if level == "info" { 3 } else { 4 }, "color": color }))
    }

    fn with(mut self, details: Value) -> Self {
        if let Value::Object(map) = details {
            self.details.extend(map.into_iter().filter(|(_, v)| !v.is_null() && v.as_str() != Some("")));
        }
        self
    }

    fn about(self, spec: &JobSpec) -> Self {
        let album = if let Work::Audio { album, .. } = &spec.work { Some(album) } else { None };
        let format = match &spec.work {
            Work::Video { format, .. } => format.label(),
            Work::Audio { format, .. } => format.label(),
            Work::Game { format, .. } => format.label(),
            Work::Iso { .. } => "ISO image",
            Work::Backup => "",
        };
        self.with(json!({
            "drive": place(&spec.source),
            "disc": spec.title(),
            "disc_type": spec.disc.kind.label(),
            "film": spec.film.as_ref().map(|film| film.title.clone()),
            "year": spec.film.as_ref().map(|film| film.year()).or(album.and_then(|a| a.date.get(..4))),
            "album": album.map(|a| a.title.clone()),
            "artist": album.map(|a| a.artist.clone()),
            "kind": if copies_disc(&spec.work) { "backup" } else { "rip" },
            "format": format,
            "folder": spec.out_dir.to_string_lossy(),
        }))
    }

    /// For trying a plugin: every detail has something in it, and the event is called "test".
    pub fn test() -> Self {
        Self::new(None, "Test from Mr. Ripper", "Messages arrive here.").with(json!({
            "drive": "/dev/sr0", "disc": "Some Film (2018)", "disc_type": "Blu-ray", "film": "Some Film", "year": "2018", "album": "Some Album",
            "artist": "Someone", "rip": 1, "kind": "rip", "format": "Lossless MKV", "folder": std::env::temp_dir().to_string_lossy(), "files": [],
            "file": "Some Film (2018).mkv", "bytes": 0, "size": size(0), "seconds": 0, "duration": words(Duration::ZERO), "percent": 50,
            "problems": [], "error": "none", "finished": 1, "with_problems": 0, "failed": 0, "cancelled": 0,
        }))
    }
}

/// Whether it keeps the disc as it is, to be ripped from later.
fn copies_disc(work: &Work) -> bool {
    matches!(work, Work::Backup | Work::Iso { .. })
}

/// How a rip ended.
pub(crate) enum Ending<'a> {
    Done,
    /// The files are there, but not all of them or not whole.
    Partial(&'a str),
    NoSpace(&'a str),
    Failed(&'a str),
    Cancelled,
}

/// How the rips since the queue was last empty ended.
#[derive(Clone, Copy, Default)]
pub(crate) struct Tally {
    pub finished: u32,
    pub problems: u32,
    pub failed: u32,
    pub cancelled: u32,
    /// Which kinds of work came to their end.
    pub rips: bool,
    pub backups: bool,
}

/// Something about a rip.
pub(crate) fn job(job: &Job, kind: EventKind, title: String, message: String) -> Happening {
    let (files, bytes, elapsed) = {
        let state = job.state();
        let files: Vec<_> = state.files.iter().map(|(path, _)| path.to_string_lossy().into_owned()).collect();
        (files, state.files.iter().map(|f| f.1).sum::<u64>(), state.elapsed())
    };
    Happening::new(Some(kind), title, message).about(&job.spec).with(json!({
        "rip": job.id,
        "files": files,
        "bytes": bytes,
        "size": size(bytes),
        "seconds": elapsed.as_secs(),
        "duration": words(elapsed),
    }))
}

pub(crate) fn queued(of: &Job) -> Happening {
    job(of, EventKind::RipQueued, format!("{} is in the queue", of.spec.title()), of.spec.summary())
}
pub(crate) fn started(of: &Job) -> Happening {
    let doing = if copies_disc(&of.spec.work) { "Backing up" } else { "Ripping" };
    job(of, EventKind::RipStarted, format!("{doing} {}", of.spec.title()), of.spec.summary())
}
pub(crate) fn progress(of: &Job, percent: u8) -> Happening {
    job(of, EventKind::RipProgress, format!("{}: {percent}%", of.spec.title()), of.spec.summary()).with(json!({ "percent": percent }))
}
pub(crate) fn disc_free(of: &Job) -> Happening {
    job(of, EventKind::DiscFree, format!("The disc can come out: {}", of.spec.title()), "It has been read.".into())
}
pub(crate) fn file_written(of: &Job, path: &std::path::Path, bytes: u64) -> Happening {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    job(of, EventKind::FileWritten, format!("Written: {name}"), size(bytes))
        .with(json!({ "file": path.to_string_lossy(), "bytes": bytes, "size": size(bytes) }))
}

/// What is wrong with the files of a rip that came to its end.
fn problems(job: &Job) -> Vec<String> {
    let state = job.state();
    if matches!(job.spec.work, Work::Audio { .. }) {
        let bad = |status: &TrackVerification| matches!(status, TrackVerification::Mismatch | TrackVerification::Errors { .. });
        return state.tracks.iter().filter(|(_, status)| bad(status)).map(|(track, status)| format!("Track {track} {}", match status {
            TrackVerification::Errors { sectors } => format!("has {sectors} sectors that could not be read"),
            other => other.words(),
        })).collect();
    }
    let lost: u64 = state.issues.iter().filter(|(_, _, recovered)| !recovered).map(|(_, count, _)| u64::from(*count)).sum();
    if lost > 0 { vec![format!("{lost} sectors could not be read")] } else { Vec::new() }
}

/// The end of a rip; may take two events. Adds it to the tally.
pub(crate) fn ended(of: &Job, ending: Ending<'_>, tally: &mut Tally) -> Vec<Happening> {
    let name = of.spec.title();
    let mut problems = problems(of);
    if let Ending::Partial(reason) = ending
        && (problems.is_empty() || !matches!(of.spec.work, Work::Audio { .. }))
    {
        problems.insert(0, reason.to_owned());
    }
    if !matches!(ending, Ending::Cancelled) {
        *(if copies_disc(&of.spec.work) { &mut tally.backups } else { &mut tally.rips }) = true;
    }
    let failed = |reason: &str| job(of, EventKind::RipFailed, format!("{name} failed"), reason.to_owned()).with(json!({ "error": reason }));
    match ending {
        Ending::Done | Ending::Partial(_) if !problems.is_empty() => {
            tally.problems += 1;
            vec![job(of, EventKind::RipProblems, format!("{name} has problems"), problems.join("\n")).with(json!({ "problems": problems }))]
        }
        Ending::Done | Ending::Partial(_) => {
            tally.finished += 1;
            let mut happening = job(of, EventKind::RipFinished, format!("{name} is ready"), String::new());
            let text = |key: &str| happening.details.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
            let message = format!("{}, {}, took {}", of.spec.summary(), text("size"), text("duration"));
            happening.details.insert("message".into(), message.into());
            vec![happening]
        }
        Ending::Cancelled => {
            tally.cancelled += 1;
            vec![job(of, EventKind::RipCancelled, format!("{name} was stopped"), String::new())]
        }
        Ending::Failed(reason) => {
            tally.failed += 1;
            vec![failed(reason)]
        }
        Ending::NoSpace(reason) => {
            tally.failed += 1;
            let space = job(of, EventKind::LowSpace, format!("No space for {name}"), reason.to_owned()).with(json!({ "error": reason }));
            let mut failed = failed(reason);
            failed.covered_by.push(EventKind::LowSpace);
            vec![space, failed]
        }
    }
}

/// The queue ran empty. `None` when everything in it was stopped by hand.
pub(crate) fn queue_finished(tally: Tally, last: &[Happening]) -> Option<Happening> {
    let Tally { finished, problems, failed, cancelled, rips, backups } = tally;
    let count = finished + problems + failed;
    if count == 0 {
        return None;
    }
    let part = |n: u32, words: &str| (n > 0).then(|| format!("{n} {words}"));
    let parts = [part(finished, "ready"), part(problems, "with problems"), part(failed, "failed"), part(cancelled, "stopped")];
    let alone = last.last().filter(|_| count + cancelled == 1);
    let text = |key: &str| alone.and_then(|h| h.details.get(key)).and_then(Value::as_str).map(str::to_owned);
    // A single rip is better told about by its name.
    let title = text("title").unwrap_or_else(|| "All rips are finished".into());
    let message = text("message").unwrap_or_else(|| parts.into_iter().flatten().collect::<Vec<_>>().join(", "));
    let mut happening = Happening::new(Some(EventKind::QueueFinished), title, message)
        .with(json!({ "finished": finished, "with_problems": problems, "failed": failed, "cancelled": cancelled }))
        // After both kinds it is for everyone.
        .with(json!({ "kind": match (rips, backups) { (true, false) => Some("rip"), (false, true) => Some("backup"), _ => None } }))
        .at_level(if failed == count { "error" } else if failed + problems > 0 { "warning" } else { "info" });
    if alone.is_some() {
        happening.covered_by = last.iter().filter_map(|h| h.kind).collect();
    }
    Some(happening)
}

/// What a look at a disc brought. `None` when there is nothing to tell.
pub fn scanned(source: &Source, result: &Result<Scan>) -> Option<Happening> {
    let need = |need: Need| {
        let kind = match need {
            Need::TrialOver | Need::KeyExpired | Need::MakeMkvTooOld => EventKind::LicenceTrouble,
            _ => EventKind::SetupNeeded,
        };
        let (title, message) = crate::setup::words(need);
        Happening::new(Some(kind), title, message)
    };
    let unreadable = |reason: String| Happening::new(Some(EventKind::DiscUnreadable), "The disc could not be read", reason.clone()).with(json!({ "error": reason }));
    let happening = match result {
        Err(Error::NoDisc | Error::Cancelled) => return None,
        Err(Error::Blocked { need: what, .. }) => need(*what),
        Err(error) => unreadable(error.to_string()),
        Ok(scan) if !scan.disc.protection.readable => match scan.disc.protection.needs.first() {
            Some(what) => need(*what),
            None => unreadable(scan.disc.protection.hint.clone().unwrap_or_else(|| "It is copy protected.".into())),
        },
        Ok(scan) => {
            let name = if scan.disc.name.is_empty() { scan.disc.kind.label() } else { &scan.disc.name };
            let name = scan.albums.first().filter(|a| !a.title.is_empty()).map_or(name, |a| &a.title);
            Happening::new(Some(EventKind::DiscReady), format!("{name} is in the drive"), scan.disc.kind.label())
        }
    };
    Some(match result {
        Ok(scan) => {
            let album = scan.albums.first().filter(|_| scan.disc.kind == DiscKind::AudioCd);
            happening.with(json!({
                "disc": scan.disc.name, "disc_type": scan.disc.kind.label(), "drive": place(source),
                "album": album.map(|a| a.title.clone()), "artist": album.map(|a| a.artist.clone()), "year": album.and_then(|a| a.date.get(..4)),
            }))
        }
        Err(_) => happening.with(json!({ "drive": place(source) })),
    })
}

pub fn film_identified(source: &Source, title: &str, year: &str) -> Happening {
    let name = crate::names::with_year(title, year);
    Happening::new(Some(EventKind::FilmIdentified), format!("This is {name}"), "")
        .with(json!({ "film": title, "year": year, "disc": name, "drive": place(source) }))
}

/// A rip began by itself under the disc's own name.
pub fn film_unknown(source: &Source, disc: &str) -> Happening {
    let message = "It was not clear which film this is. It is ripped under the disc's name, so check that name afterwards.";
    Happening::new(Some(EventKind::FilmUnknown), format!("Which film is {disc}?"), message).with(json!({ "disc": disc, "drive": place(source) }))
}

/// Tells when MakeMKV's trial or key ends within a week.
pub fn licence_ends(licence: &Licence) -> Option<Happening> {
    let (Licence::Trial { until } | Licence::Key { until, .. }) = licence else { return None };
    let left = day_of(until)? - today();
    let what = if matches!(licence, Licence::Trial { .. }) { "MakeMKV's free trial" } else { "MakeMKV's key" };
    (0..=7).contains(&left).then(|| {
        Happening::new(Some(EventKind::LicenceTrouble), format!("{what} ends soon"), format!("It is good until {until}. Blu-ray and 4K discs then need a new key; DVDs stay free."))
    })
}

/// Makes events of what the drives look like. The first look only shows where things stand.
#[derive(Default)]
pub struct DriveNews {
    /// The sectors of the disc in each drive, by path; `None` without one.
    known: Option<BTreeMap<String, (String, Option<u64>)>>,
}

impl DriveNews {
    pub fn look(&mut self, drives: &[DriveStatus]) -> Vec<Happening> {
        let before = self.known.take();
        let mut now = BTreeMap::new();
        let mut news = Vec::new();
        let tell = |kind, title: String, message: &str, drive: &str| Happening::new(Some(kind), title, message).with(json!({ "drive": drive }));
        for drive in drives {
            let old = before.as_ref().and_then(|b| b.get(&drive.path));
            let had = old.and_then(|(_, disc)| *disc);
            let disc = match drive.tray {
                TrayState::Loaded | TrayState::Incompatible => Some(if drive.sectors == 0 { had.unwrap_or(0) } else { drive.sectors }),
                TrayState::Busy => had.or(Some(drive.sectors)),
                TrayState::Open | TrayState::Empty => None,
            };
            if before.is_some() {
                if old.is_none() {
                    news.push(tell(EventKind::DriveConnected, format!("{} is connected", drive.name), "", &drive.path));
                }
                let swapped = matches!((had, disc), (Some(a), Some(b)) if a != 0 && a != b);
                if had.is_some() && (disc.is_none() || swapped) {
                    news.push(tell(EventKind::DiscRemoved, "The disc came out".into(), &drive.name, &drive.path));
                }
                if disc.is_some() && (had.is_none() || swapped) {
                    news.push(tell(EventKind::DiscInserted, "A disc went in".into(), &drive.name, &drive.path));
                }
            }
            now.insert(drive.path.clone(), (drive.name.clone(), disc));
        }
        for (path, (name, _)) in before.iter().flatten().filter(|(path, _)| !now.contains_key(*path)) {
            news.push(tell(EventKind::DriveDisconnected, format!("{name} is no longer connected"), "", path));
        }
        self.known = Some(now);
        news
    }
}

fn place(source: &Source) -> String {
    match source {
        Source::Drive(path) => path.clone(),
        Source::Iso(path) | Source::Folder(path) => path.to_string_lossy().into_owned(),
    }
}

pub(crate) fn size(bytes: u64) -> String {
    if bytes < 1_000_000_000 { format!("{:.0} MB", bytes as f64 / 1e6) } else { format!("{:.1} GB", bytes as f64 / 1e9) }
}

fn words(time: Duration) -> String {
    match time.as_secs() {
        s @ 0..60 => format!("{s} s"),
        s @ 60..3600 => format!("{} min", (s + 30) / 60),
        s => format!("{} h {:02} min", s / 3600, s / 60 % 60),
    }
}

/// Year, month and day of a day counted from 1970 (Howard Hinnant's algorithm).
fn civil(day: i64) -> (i64, i64, i64) {
    let z = day + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, doy - (153 * mp + 2) / 5 + 1)
}

fn seconds(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}
fn today() -> i64 {
    seconds(SystemTime::now()) / 86_400
}

fn utc(time: SystemTime) -> String {
    let s = seconds(time);
    let (year, month, day) = civil(s / 86_400);
    let s = s % 86_400;
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", s / 3600, s / 60 % 60, s % 60)
}

/// The day a date names, counted from 1970: "2027-01-23", "Jan 23, 2027" or "23 January 2027". `None` when it is not
/// clear, as in "01/02/2027".
fn day_of(text: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let text = text.to_lowercase();
    let parts: Vec<&str> = text.split(|c: char| !c.is_alphanumeric()).filter(|p| !p.is_empty()).collect();
    let named = parts.iter().find_map(|p| MONTHS.iter().position(|m| p.starts_with(m))).map(|m| m as i64 + 1);
    let numbers: Vec<i64> = parts.iter().filter_map(|p| p.parse().ok()).collect();
    let year = *numbers.iter().find(|n| (2000..3000).contains(*n))?;
    let (month, day) = match (named, numbers.first() == Some(&year)) {
        (Some(month), _) => (month, *numbers.iter().find(|n| (1..=31).contains(*n))?),
        (None, true) => (*numbers.get(1)?, *numbers.get(2)?),
        _ => return None,
    };
    let guess = (year - 1970) * 365;
    (guess..guess + 800).find(|day_number| civil(*day_number) == (year, month, day))
}

pub(crate) fn computer() -> String {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
        let said = || crate::tools::prepare_command("hostname".as_ref(), &[]).output().ok().map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
        let name = std::fs::read_to_string("/proc/sys/kernel/hostname").ok().or_else(|| std::env::var("COMPUTERNAME").ok()).or_else(said);
        name.unwrap_or_default().trim().to_owned()
    })
    .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(utc(UNIX_EPOCH + Duration::from_secs(1_767_225_599)), "2025-12-31T23:59:59Z");
        assert_eq!(civil(day_of("Feb 29, 2028").unwrap()), (2028, 2, 29));
        assert_eq!(day_of("2027-01-23"), day_of("23 January 2027"));
        assert!(day_of("2027-01-23").is_some());
        assert_eq!(day_of("01/02/2027"), None);
        assert_eq!(day_of(""), None);
    }

    #[test]
    fn a_licence_is_only_mentioned_near_its_end() {
        let until = |days: i64| {
            let (y, m, d) = civil(today() + days);
            licence_ends(&Licence::Trial { until: format!("{y}-{m:02}-{d:02}") }).is_some()
        };
        assert_eq!([until(-1), until(0), until(7), until(8)], [false, true, true, false]);
        assert!(licence_ends(&Licence::TrialNotStarted).is_none());
    }

    #[test]
    fn drives_are_news_only_when_they_change() {
        let drive = |path: &str, tray, sectors| DriveStatus { path: path.into(), name: "Drive".into(), model: String::new(), tray, sectors };
        let mut news = DriveNews::default();
        let mut look = |drives: &[DriveStatus]| news.look(drives).iter().map(|h| h.kind.unwrap().id()).collect::<Vec<_>>();
        assert!(look(&[drive("a", TrayState::Loaded, 100)]).is_empty());
        assert!(look(&[drive("a", TrayState::Busy, 100)]).is_empty());
        assert_eq!(look(&[drive("a", TrayState::Open, 0)]), ["disc.removed"]);
        assert_eq!(look(&[drive("a", TrayState::Loaded, 0)]), ["disc.inserted"]);
        assert!(look(&[drive("a", TrayState::Loaded, 100)]).is_empty());
        assert_eq!(look(&[drive("a", TrayState::Loaded, 200)]), ["disc.removed", "disc.inserted"]);
        assert_eq!(look(&[drive("a", TrayState::Loaded, 200), drive("b", TrayState::Empty, 0)]), ["drive.connected"]);
        assert_eq!(look(&[drive("b", TrayState::Empty, 0)]), ["drive.disconnected"]);
    }

    #[test]
    fn a_test_has_every_detail() {
        let test = Happening::test();
        for (name, _) in DETAILS {
            assert!(test.details.contains_key(*name), "{name}");
        }
        assert_eq!(test.details.len(), DETAILS.len());
    }

    #[test]
    fn what_a_scan_brings() {
        let source = Source::Drive("a".into());
        let kind = |result| scanned(&source, &result).and_then(|h| h.kind);
        assert_eq!(kind(Err(Error::NoDisc)), None);
        assert_eq!(kind(Err(Error::other("scratched"))), Some(EventKind::DiscUnreadable));
        let mut scan = Scan::default();
        scan.disc.protection.needs = vec![Need::MakeMkv];
        assert_eq!(kind(Ok(scan.clone())), Some(EventKind::SetupNeeded));
        scan.disc.protection.needs = vec![Need::TrialOver];
        assert_eq!(kind(Ok(scan.clone())), Some(EventKind::LicenceTrouble));
        scan.disc.protection.readable = true;
        assert_eq!(kind(Ok(scan)), Some(EventKind::DiscReady));
    }
}
