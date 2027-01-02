use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DiscKind {
    AudioCd,
    Dvd,
    BluRay,
    UltraHd,
    Game,
    Data,
    #[default]
    Unknown,
}

impl DiscKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::AudioCd => "Audio CD",
            Self::Dvd => "DVD",
            Self::BluRay => "Blu-ray",
            Self::UltraHd => "4K Ultra HD",
            Self::Game => "Game disc",
            Self::Data => "Data disc",
            Self::Unknown => "Disc",
        }
    }
    pub fn is_video(self) -> bool {
        matches!(self, Self::Dvd | Self::BluRay | Self::UltraHd)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GamePlatform {
    WindowsPc,
    DosPc,
    PlayStation,
    PlayStation2,
    Psp,
    GameCube,
    Wii,
    #[default]
    Generic,
}

impl GamePlatform {
    pub fn label(self) -> &'static str {
        match self {
            Self::WindowsPc => "Windows PC game",
            Self::DosPc => "DOS PC game",
            Self::PlayStation => "PlayStation game",
            Self::PlayStation2 => "PlayStation 2 game",
            Self::Psp => "PSP game",
            Self::GameCube => "GameCube game",
            Self::Wii => "Wii game",
            Self::Generic => "ROM game disc",
        }
    }

    /// Consoles boot from a disc image in an emulator, never from loose files.
    pub fn is_console(self) -> bool {
        matches!(self, Self::PlayStation | Self::PlayStation2 | Self::Psp | Self::GameCube | Self::Wii)
    }

    /// GameCube and Wii discs, which have no PC-readable filesystem.
    pub fn is_nintendo(self) -> bool {
        matches!(self, Self::GameCube | Self::Wii)
    }

    pub fn runtime_hint(self) -> &'static str {
        match self {
            Self::WindowsPc => "Runs natively on Windows and via Wine on Linux",
            Self::DosPc => "Runs via DOSBox on both Windows and Linux",
            Self::PlayStation => "Runs via DuckStation or RetroArch on Windows and Linux",
            Self::PlayStation2 => "Runs via PCSX2 or RetroArch on Windows and Linux",
            Self::Psp => "Runs via PPSSPP or RetroArch on Windows and Linux",
            Self::GameCube | Self::Wii => "Runs via Dolphin on Windows and Linux",
            Self::Generic => "Disc image with cross-platform launchers",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GameInfo {
    pub platform: GamePlatform,
    /// Exact ISO 9660 / UDF volume label, preserved for CD-ROM drive checks.
    pub volume_label: String,
    /// Relative path on disc from `autorun.inf` (`open=...`), if present.
    pub autorun: Option<String>,
    /// Relative path on disc to a detected installer (e.g. `setup.exe`).
    pub installer: Option<String>,
    /// Relative path on disc to a direct-run executable, if any.
    pub executable: Option<String>,
    /// Relative path on disc to the file with the disc's icon: an `.ico`, or a program or library that holds one.
    pub icon: Option<String>,
    /// Which icon of that file; a negative one is a resource's own number.
    #[serde(default)]
    pub icon_index: i32,
    /// Recommended Windows compatibility mode (`"win98"`, `"winxp"`, `"win10"`).
    pub win_compat: String,
    /// True if the disc also contains CD-DA audio tracks (mixed-mode CD).
    pub has_audio_tracks: bool,
    /// Total number of files discovered on the disc.
    pub files: u64,
}

/// Where the media comes from.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Source {
    /// A drive: `/dev/sr0`, `\\.\D:` or `/dev/disk4`.
    Drive(String),
    Iso(PathBuf),
    /// A folder that holds `VIDEO_TS` or `BDMV`.
    Folder(PathBuf),
}

impl Source {
    /// What a typed or dropped path means. Picking `VIDEO_TS` or `BDMV` itself means the disc around it.
    pub fn guess(text: impl AsRef<Path>) -> Self {
        let path = text.as_ref();
        let name = path.to_string_lossy();
        let bytes = name.as_bytes();
        let letter = cfg!(windows) && (bytes.len() == 2 || bytes.len() == 3) && bytes[1] == b':';
        if letter {
            return Self::Drive(format!(r"\\.\{}", &name[..2]));
        }
        if name.starts_with("/dev/") || name.starts_with(r"\\.\") {
            return Self::Drive(name.into_owned());
        }
        let inside = path.file_name().is_some_and(|n| n.eq_ignore_ascii_case("VIDEO_TS") || n.eq_ignore_ascii_case("BDMV"));
        let path = if inside { path.parent().unwrap_or(path) } else { path };
        if path.is_dir() { Self::Folder(path.to_owned()) } else { Self::Iso(path.to_owned()) }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Protection {
    /// "CSS", "AACS", "AACS 2", "BD+", "Cinavia"...
    pub schemes: Vec<String>,
    /// Whether an installed backend can read the content.
    pub readable: bool,
    /// What the user can do when it is not readable.
    pub hint: Option<String>,
    /// What has to be installed or sorted out first. A readable disc can have some too: it is then only better with them.
    #[serde(default)]
    pub needs: Vec<Need>,
}

/// Something outside Mr. Ripper that stands between a disc and its files.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Need {
    /// Scrambled DVDs are read with libdvdcss or MakeMKV.
    DvdReader,
    MakeMkv,
    /// MakeMKV is installed, but its trial has to be started in its own window.
    TrialNotStarted,
    TrialOver,
    KeyExpired,
    MakeMkvTooOld,
    /// The drive's firmware does not hand out 4K discs.
    Drive4k,
    /// Some Blu-ray menus are Java programs, which MakeMKV runs to find the right title.
    Java,
    /// Linux only: the system's generic driver for disc drives is not loaded.
    DriveDriver,
    /// The user may not use the drive.
    DriveAccess,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Disc {
    pub kind: DiscKind,
    pub label: String,
    /// A readable title guessed from the label or the disc's own metadata ("Avatar Aang The Last Airbender").
    pub name: String,
    pub bytes: u64,
    pub sectors: u64,
    pub protection: Protection,
    pub titles: Vec<Title>,
    /// Audio CD tracks; empty for video discs.
    pub tracks: Vec<AudioTrack>,
    /// Game disc metadata when `kind == DiscKind::Game`.
    #[serde(default)]
    pub game: Option<GameInfo>,
    /// Which engine scanned it: "native" or "makemkv".
    pub engine: String,
}

impl Disc {
    pub fn main_title(&self) -> Option<&Title> {
        self.titles.iter().find(|t| t.main).or_else(|| self.titles.iter().max_by_key(|t| t.duration))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Title {
    /// Stable within a scan, what rip calls take.
    pub id: u32,
    /// "Title 3", or the playlist's name.
    pub name: String,
    /// Where it is on the disc: "VTS 02, PGC 1" or "00800.mpls".
    pub origin: String,
    pub duration: Duration,
    pub bytes: u64,
    /// Chapter start times. The first is zero.
    pub chapters: Vec<Duration>,
    pub streams: Vec<Stream>,
    /// Clip or cell order, for telling obfuscated playlists apart ("00055,00056").
    pub segments: String,
    pub angle: u8,
    pub angles: u8,
    /// The title guessed to be the film (or an episode, when several share this flag).
    pub main: bool,
    /// Why, in words the user can read: "Longest title with the most chapters".
    pub reason: String,
    /// Same content as this earlier title.
    pub duplicate_of: Option<u32>,
    /// Sector ranges it covers as (first, one past the last), for the disc surface map.
    pub regions: Vec<(u64, u64)>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StreamKind {
    #[default]
    Video,
    Audio,
    Subtitle,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Stream {
    /// Position within the title, counting all kinds: what stream selections name.
    pub index: u32,
    pub kind: StreamKind,
    /// The PID (Blu-ray) or the substream/stream id (DVD, e.g. 0x80, 0x20, 0xE0).
    pub id: u32,
    /// "MPEG-2", "H.264", "HEVC", "VC-1", "AC-3", "E-AC-3", "DTS", "DTS-HD MA", "TrueHD", "TrueHD Atmos", "LPCM", "PGS", "VobSub".
    pub codec: String,
    /// ISO 639-2 code, or empty.
    pub language: String,
    pub width: u32,
    pub height: u32,
    pub frame_rate: f64,
    pub aspect: String,
    /// "HDR10", "Dolby Vision", "HDR10+" or empty.
    pub hdr: String,
    pub channels: u8,
    /// "5.1", "7.1", "Stereo".
    pub layout: String,
    pub sample_rate: u32,
    pub bits: u8,
    pub forced: bool,
    pub commentary: bool,
    pub default: bool,
    /// Taken out of the stream before it by MakeMKV: the lossy core of an HD track, or the forced part of a
    /// subtitle. The latter is missing from the rip when it turns out empty.
    pub derived: bool,
    /// Extra words from the disc ("Director's comments").
    pub note: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioTrack {
    pub number: u8,
    pub start_lba: u32,
    pub sectors: u32,
    /// Sectors before index 1 (the gap that belongs to the track before it).
    pub pregap: u32,
    pub isrc: Option<String>,
    pub pre_emphasis: bool,
    /// False for the data track of an enhanced CD.
    pub audio: bool,
    /// From CD-Text or an online lookup.
    pub title: String,
    pub artist: String,
}

impl AudioTrack {
    pub fn duration(&self) -> Duration {
        Duration::from_secs_f64(f64::from(self.sectors) / 75.0)
    }
}

/// How sure we are that a CD track was read right.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrackVerification {
    /// Matches rips by this many other people.
    AccurateRip { confidence: u32, version: u8 },
    /// Not in the database, or no match, but two independent reads agree.
    TestAndCopy,
    /// Read once without reported errors.
    ReadOnce,
    /// In the database, and different: a read error or another pressing.
    Mismatch,
    /// These many sectors stayed unreadable or never agreed.
    Errors { sectors: u32 },
}

impl TrackVerification {
    pub fn words(&self) -> String {
        match self {
            Self::AccurateRip { confidence, .. } => format!("exact, matches {confidence} other rips"),
            Self::TestAndCopy => "read twice with the same result".into(),
            Self::ReadOnce => "read without errors; nobody to compare with".into(),
            Self::Mismatch => "differs from other people's rips".into(),
            Self::Errors { sectors } => format!("{sectors} sectors could not be read"),
        }
    }
}

/// Album metadata, from CD-Text or MusicBrainz, that the user can edit.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Album {
    pub title: String,
    pub artist: String,
    pub date: String,
    pub genre: String,
    pub label: String,
    pub barcode: String,
    pub country: String,
    pub disc_number: u32,
    pub disc_total: u32,
    pub tracks: Vec<TrackMeta>,
    pub musicbrainz_release: String,
    /// JPEG or PNG bytes.
    #[serde(skip)]
    pub cover: Option<Vec<u8>>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TrackMeta {
    pub number: u8,
    pub title: String,
    pub artist: String,
    pub isrc: String,
}
