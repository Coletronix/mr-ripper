//! Rip jobs: tools, muxing, encoding, MakeMKV, naming, metadata

pub mod backups;
pub mod events;
pub mod ffmpeg;
pub mod film;
pub mod game;
pub mod icon;
pub mod job;
pub mod library;
pub mod makemkv;
pub mod makemkv_status;
pub mod names;
pub mod naming;
pub mod picks;
pub mod plugins;
pub mod probe;
pub mod queue;
pub mod session;
pub mod settings;
pub mod setup;
pub mod space;
pub mod titles;
pub mod tools;
pub mod watch;

/// The front cover of a MusicBrainz release.
pub fn cover(release: &str) -> mrr_core::Result<Option<Vec<u8>>> {
    mrr_cdda::musicbrainz::fetch_cover(release)
}
