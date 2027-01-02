//! Everything the user can choose, saved as JSON.
use crate::film::{Database, tmdb::Tmdb, wikidata::Wikidata};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoFormat {
    /// Every selected track, bit for bit, in Matroska.
    #[default]
    LosslessMkv,
    /// Smaller files, re-encoded.
    Hevc,
    H264,
    Av1,
}

impl VideoFormat {
    pub const ALL: [Self; 4] = [Self::LosslessMkv, Self::Hevc, Self::H264, Self::Av1];
    pub fn label(self) -> &'static str {
        match self {
            Self::LosslessMkv => "Lossless MKV",
            Self::Hevc => "HEVC (smaller)",
            Self::H264 => "H.264 (plays anywhere)",
            Self::Av1 => "AV1 (smallest)",
        }
    }
    pub fn note(self) -> &'static str {
        match self {
            Self::LosslessMkv => "Exact copy of the disc's video, audio and subtitles",
            Self::Hevc => "About a quarter of the size, keeps HDR",
            Self::H264 => "For older TVs, phones and browsers",
            Self::Av1 => "Best quality per byte, slow to make",
        }
    }
    pub fn extension(self) -> &'static str {
        // Browsers and phones want MP4, which cannot hold a disc's picture subtitles.
        if self == Self::H264 { "mp4" } else { "mkv" }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioFormat {
    #[default]
    Flac,
    Alac,
    Wav,
    Mp3,
    Aac,
    Opus,
}

impl AudioFormat {
    pub const ALL: [Self; 6] = [Self::Flac, Self::Alac, Self::Wav, Self::Mp3, Self::Aac, Self::Opus];
    pub fn label(self) -> &'static str {
        match self {
            Self::Flac => "FLAC",
            Self::Alac => "ALAC",
            Self::Wav => "WAV",
            Self::Mp3 => "MP3 V0",
            Self::Aac => "AAC 256k",
            Self::Opus => "Opus 160k",
        }
    }
    pub fn note(self) -> &'static str {
        match self {
            Self::Flac => "Lossless, tagged, plays nearly everywhere",
            Self::Alac => "Lossless for Apple Music and iPhone",
            Self::Wav => "Uncompressed, no tags",
            Self::Mp3 => "Lossy, plays on anything",
            Self::Aac => "Lossy, good on Apple devices",
            Self::Opus => "Lossy, best quality per byte",
        }
    }
    pub fn extension(self) -> &'static str {
        match self {
            Self::Flac => "flac",
            Self::Alac | Self::Aac => "m4a",
            Self::Wav => "wav",
            Self::Mp3 => "mp3",
            Self::Opus => "opus",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum GameFormat {
    /// Disc image plus extracted disc files and Windows/Linux launchers (no root/mount needed on Linux).
    #[default]
    PlayableBundle,
    /// Disc image plus Windows/Linux launchers (smaller; mounts the ISO when launching).
    IsoWithLaunchers,
}

impl GameFormat {
    pub const ALL: [Self; 2] = [Self::PlayableBundle, Self::IsoWithLaunchers];
    pub fn label(self) -> &'static str {
        match self {
            Self::PlayableBundle => "Playable bundle (Win + Linux)",
            Self::IsoWithLaunchers => "ISO + launchers (smaller)",
        }
    }
    pub fn note(self) -> &'static str {
        match self {
            Self::PlayableBundle => "ISO image, extracted disc files, and ready-to-run Windows & Linux launchers",
            Self::IsoWithLaunchers => "ISO image with Windows & Linux launchers that mount the image on play",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CdMode {
    Fast,
    #[default]
    Secure,
    Paranoid,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum EngineChoice {
    /// Native reading first; MakeMKV when the disc needs it.
    #[default]
    Auto,
    Native,
    MakeMkv,
}

/// Ready-made ways to name films.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Names {
    Plain,
    /// Says which disc a film came from, so that Jellyfin lists a DVD and a Blu-ray of it as two versions.
    Jellyfin,
}

impl Names {
    pub fn film(self) -> &'static str {
        match self {
            Self::Plain => "{name}/{name}",
            Self::Jellyfin => "{name}/{name} - {source}",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub video_dir: PathBuf,
    pub music_dir: PathBuf,
    pub games_dir: PathBuf,
    /// Where copies of whole discs go.
    pub backup_dir: PathBuf,
    /// More folders to look for such copies in. Nothing is written there.
    pub backup_folders: Vec<PathBuf>,
    pub video_format: VideoFormat,
    /// 0 (best) to 51; a sensible value per codec is used when `None`.
    pub video_quality: Option<u8>,
    pub hardware_encoding: bool,
    pub audio_format: AudioFormat,
    pub game_format: GameFormat,
    pub movie_template: String,
    pub episode_template: String,
    /// For titles ripped together with the film they belong to.
    pub extra_template: String,
    pub music_template: String,
    /// Find out which film a disc holds when films are named for Jellyfin.
    pub film_lookup: bool,
    /// Optional personal key for The Movie Database (overrides the built-in TMDB key when set).
    pub tmdb_key: String,
    /// Titles shorter than this many seconds are hidden and never picked.
    pub min_title_seconds: u32,
    /// ISO 639-2 codes, best first. Empty keeps every language.
    pub audio_languages: Vec<String>,
    pub subtitle_languages: Vec<String>,
    pub keep_commentary: bool,
    pub engine: EngineChoice,
    pub cd_mode: CdMode,
    /// Read offset in samples per drive ("HL-DT-ST BD-RE WH14NS40").
    pub drive_offsets: std::collections::BTreeMap<String, i32>,
    pub accurate_rip: bool,
    pub online_metadata: bool,
    pub write_cue: bool,
    pub write_log: bool,
    pub eject_when_done: bool,
    /// Start ripping the best pick as soon as a disc is scanned.
    pub auto_rip: bool,
    /// Paths typed in by the user for tools that are not on PATH.
    pub tool_paths: crate::tools::ToolPaths,
    /// What is done when something happens, by plugin.
    pub plugins: std::collections::BTreeMap<String, crate::plugins::Choices>,
    /// The end of MakeMKV's trial or key that was told about already.
    pub licence_told: String,
}

impl Default for Settings {
    fn default() -> Self {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from).unwrap_or_default();
        let videos = if cfg!(target_os = "macos") { "Movies" } else { "Videos" };
        Self {
            video_dir: home.join(videos),
            backup_dir: home.join(videos).join("Disc backups"),
            backup_folders: Vec::new(),
            music_dir: home.join("Music"),
            games_dir: home.join("Games"),
            video_format: VideoFormat::default(),
            video_quality: None,
            hardware_encoding: true,
            audio_format: AudioFormat::default(),
            game_format: GameFormat::default(),
            movie_template: Names::Plain.film().into(),
            episode_template: "{name}/{name} - {title_no:02}".into(),
            extra_template: "{name}/Extras/{film} - Extra {title_no:02}".into(),
            music_template: "{artist}/{album}/{track:02} - {title}".into(),
            film_lookup: true,
            tmdb_key: String::new(),
            min_title_seconds: 120,
            audio_languages: Vec::new(),
            subtitle_languages: Vec::new(),
            keep_commentary: true,
            engine: EngineChoice::default(),
            cd_mode: CdMode::default(),
            drive_offsets: Default::default(),
            accurate_rip: true,
            online_metadata: true,
            write_cue: true,
            write_log: true,
            eject_when_done: false,
            auto_rip: false,
            tool_paths: Default::default(),
            plugins: Default::default(),
            licence_told: String::new(),
        }
    }
}

/// Where settings live on this system.
pub fn config_dir() -> PathBuf {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let base = if cfg!(windows) {
        var("APPDATA")
    } else if cfg!(target_os = "macos") {
        var("HOME").map(|h| h.join("Library/Application Support"))
    } else {
        var("XDG_CONFIG_HOME").or_else(|| var("HOME").map(|h| h.join(".config")))
    };
    base.unwrap_or_else(std::env::temp_dir).join("mr-ripper")
}

impl Settings {
    /// Where films are looked up, when they are named for Jellyfin and the lookup is on: TMDB by default
    /// (using the built-in key so full metadata, posters, backdrops and logos work out of the box, with
    /// Wikidata/Wikipedia/IMDb fallback), or the user's own TMDB key when configured.
    /// Other layouts send nothing online and get no `movie.nfo` or artwork.
    pub fn film_database(&self) -> Option<Database> {
        let wanted = self.film_lookup && self.names() == Some(Names::Jellyfin);
        wanted.then(|| match Tmdb::new(&self.tmdb_key) {
            Some(tmdb) => Database::Tmdb(tmdb),
            None => Database::Auto { tmdb: Tmdb::default(), fallback: Wikidata::default() },
        })
    }

    /// `None` when the user wrote a template of their own.
    pub fn names(&self) -> Option<Names> {
        [Names::Plain, Names::Jellyfin].into_iter().find(|names| names.film() == self.movie_template)
    }

    /// What is saved, and a word about it if that is damaged. Nothing on the disk is changed.
    pub fn load() -> (Self, Option<String>) {
        Self::load_from(&config_dir())
    }

    fn load_from(dir: &Path) -> (Self, Option<String>) {
        let path = dir.join(FILE);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => return (Self::default(), None),
            Err(error) => return (Self::default(), Some(format!("{} cannot be read ({error}), so the settings are as at first", path.display()))),
        };
        match serde_json::from_slice(&bytes) {
            Ok(settings) => (settings, None),
            Err(error) => {
                log::warn!("{}: {error}", path.display());
                let (settings, found) = Self::salvage(&bytes);
                let rest = if found { "what could not be read is as at first" } else { "the settings are as at first" };
                (settings, Some(format!("The settings file is damaged; {rest}")))
            }
        }
    }

    /// Every setting of a damaged file that makes sense by itself, and whether there was any.
    fn salvage(bytes: &[u8]) -> (Self, bool) {
        let mut settings = Self::default();
        let Ok(Value::Object(found)) = serde_json::from_slice(bytes) else { return (settings, false) };
        let mut kept = false;
        for (name, value) in found {
            let Ok(Value::Object(mut all)) = serde_json::to_value(&settings) else { continue };
            if all.insert(name, value).is_some()
                && let Ok(better) = serde_json::from_value(Value::Object(all))
            {
                (settings, kept) = (better, true);
            }
        }
        (settings, kept)
    }

    /// Puts a damaged file aside before the next save takes its place. Returns where it is now.
    pub fn keep_damaged() -> std::io::Result<PathBuf> {
        let dir = config_dir();
        crate::naming::place(&dir.join(FILE), &dir.join("settings-damaged.json"))
    }

    /// Saves what has changed since `before`, which is what was loaded or saved last. Whatever another Mr. Ripper has
    /// saved since then stays, and is in the settings that are returned.
    pub fn save(&self, before: &Self) -> std::io::Result<Self> {
        self.save_in(&config_dir(), before)
    }

    fn save_in(&self, dir: &Path, before: &Self) -> std::io::Result<Self> {
        let theirs = std::fs::read(dir.join(FILE)).ok().and_then(|bytes| serde_json::from_slice::<Self>(&bytes).ok());
        let all = match theirs {
            Some(theirs) if theirs != *before => {
                let value = |settings: &Self| serde_json::to_value(settings).map_err(std::io::Error::other);
                merge(Some(value(before)?), Some(value(self)?), Some(value(&theirs)?))
                    .and_then(|merged| serde_json::from_value(merged).ok())
                    .unwrap_or_else(|| self.clone())
            }
            _ => self.clone(),
        };
        write_config(dir, FILE, &serde_json::to_vec_pretty(&all).map_err(std::io::Error::other)?)?;
        Ok(all)
    }
}

const FILE: &str = "settings.json";

/// What two programs made of the same value: each one's changes, and ours where both changed the same thing.
fn merge(before: Option<Value>, ours: Option<Value>, theirs: Option<Value>) -> Option<Value> {
    match (before, ours, theirs) {
        (before, ours, theirs) if ours == before => theirs,
        (before, Some(Value::Object(mut ours)), Some(Value::Object(mut theirs))) => {
            let mut before = if let Some(Value::Object(before)) = before { before } else { Map::new() };
            let names: BTreeSet<String> = ours.keys().chain(theirs.keys()).cloned().collect();
            let merged = names.into_iter().filter_map(|name| {
                let value = merge(before.remove(&name), ours.remove(&name), theirs.remove(&name))?;
                Some((name, value))
            });
            Some(Value::Object(merged.collect()))
        }
        (_, ours, _) => ours,
    }
}

/// Writes a file of the program's own, whole or not at all.
pub fn write_config(dir: &Path, name: &str, data: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    // Another Mr. Ripper may be saving as well.
    let temporary = dir.join(format!("{name}.{}.new", std::process::id()));
    let write = || {
        std::fs::write(&temporary, [])?;
        // Links and keys in it are nobody else's business.
        #[cfg(unix)]
        std::fs::set_permissions(&temporary, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
        let mut file = std::fs::File::create(&temporary)?;
        file.write_all(data)?;
        file.sync_all()?;
        std::fs::rename(&temporary, dir.join(name))
    };
    write().inspect_err(|_| {
        std::fs::remove_file(&temporary).ok();
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn film_database_uses_tmdb_by_default_for_jellyfin() {
        let mut settings = Settings::default();
        assert!(settings.film_database().is_none(), "Plain naming stays offline");

        settings.movie_template = Names::Jellyfin.film().into();
        let db = settings.film_database().expect("Jellyfin enables lookup with built-in TMDB key");
        assert!(matches!(db, Database::Auto { .. }));
        assert!(db.tmdb().is_some());

        settings.tmdb_key = "custom-key".into();
        let db = settings.film_database().expect("custom key uses TMDB directly");
        assert!(matches!(db, Database::Tmdb(_)));

        settings.film_lookup = false;
        assert!(settings.film_database().is_none(), "turning film_lookup off disables lookup");
    }

    #[test]
    fn a_damaged_file_costs_only_what_is_damaged() {
        let dir = tempfile::tempdir().unwrap();
        let load = |text: &str| {
            std::fs::write(dir.path().join(FILE), text).unwrap();
            Settings::load_from(dir.path())
        };
        let (settings, trouble) = load(r#"{"video_dir": "/films", "video_format": "Betamax", "min_title_seconds": -4, "auto_rip": true, "other": 1}"#);
        assert!(trouble.is_some() && settings.auto_rip);
        assert_eq!(settings.video_dir, Path::new("/films"));
        assert_eq!((settings.video_format, settings.min_title_seconds), (VideoFormat::default(), 120));

        for text in ["", "\0\0\0\0", r#"{"video_dir": "/fil"#, "null"] {
            let (settings, trouble) = load(text);
            assert!(trouble.is_some() && settings == Settings::default(), "{text:?}");
        }
        std::fs::remove_file(dir.path().join(FILE)).unwrap();
        assert_eq!(Settings::load_from(dir.path()), (Settings::default(), None), "the first start is no trouble");
    }

    #[test]
    fn two_programs_keep_each_others_changes() {
        let dir = tempfile::tempdir().unwrap();
        let mut start = Settings::default();
        start.drive_offsets.insert("Old drive".into(), 6);
        start.save_in(dir.path(), &Settings::default()).unwrap();

        let (mut first, mut second) = (start.clone(), start.clone());
        first.video_dir = "/first".into();
        first.drive_offsets.insert("First drive".into(), 102);
        let first = first.save_in(dir.path(), &start).unwrap();
        second.auto_rip = true;
        second.drive_offsets.remove("Old drive");
        second.drive_offsets.insert("Second drive".into(), 667);
        let both = second.save_in(dir.path(), &start).unwrap();

        assert_eq!(both.video_dir, first.video_dir);
        assert!(both.auto_rip);
        assert_eq!(both.drive_offsets.into_iter().collect::<Vec<_>>(), [("First drive".into(), 102), ("Second drive".into(), 667)]);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "no temporary file stays");
    }
}
