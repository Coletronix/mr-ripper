//! Extended M3U8 playlist writer for ripped audio tracks.

use mrr_core::{Album, AudioTrack};
use std::fmt::Write;

/// One entry in an Extended M3U8 playlist.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub duration_secs: u64,
    pub artist: String,
    pub title: String,
    pub path: String,
}

fn clean_line(s: &str) -> String {
    s.replace(['\r', '\n'], " ").trim().to_owned()
}

/// Format an Extended M3U8 playlist from explicit entries.
pub fn format(entries: &[Entry]) -> String {
    let mut out = String::from("#EXTM3U\n");
    for entry in entries {
        let artist = clean_line(&entry.artist);
        let title = clean_line(&entry.title);
        let path = clean_line(&entry.path);
        let display = match (artist.is_empty(), title.is_empty()) {
            (false, false) => format!("{artist} - {title}"),
            (true, false) => title,
            (false, true) => artist,
            (true, true) => path.clone(),
        };
        let _ = writeln!(out, "#EXTINF:{},{display}", entry.duration_secs);
        let _ = writeln!(out, "{path}");
    }
    out
}

/// Build an Extended M3U8 playlist for audio tracks paired with their output filenames.
///
/// `filenames` corresponds 1-to-1 with audio tracks in `tracks` (data tracks are skipped).
pub fn from_tracks(
    album: Option<&Album>,
    tracks: &[AudioTrack],
    filenames: &[String],
) -> String {
    let mut entries = Vec::new();
    let audio_tracks = tracks.iter().filter(|t| t.audio);
    for (track, path) in audio_tracks.zip(filenames) {
        let meta = album.and_then(|a| a.tracks.iter().find(|m| m.number == track.number));
        let title = meta
            .map(|m| m.title.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| (!track.title.is_empty()).then_some(track.title.as_str()))
            .unwrap_or("")
            .to_owned();
        let artist = meta
            .map(|m| m.artist.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| (!track.artist.is_empty()).then_some(track.artist.as_str()))
            .or_else(|| album.map(|a| a.artist.as_str()).filter(|s| !s.is_empty()))
            .unwrap_or("")
            .to_owned();
        let duration_secs = track.duration().as_secs_f64().round() as u64;
        entries.push(Entry { duration_secs, artist, title, path: path.clone() });
    }
    format(&entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mrr_core::TrackMeta;

    #[test]
    fn formats_extended_m3u8_skipping_data_tracks() {
        let tracks = vec![
            AudioTrack { number: 1, start_lba: 0, sectors: 75 * 185, audio: true, ..Default::default() },
            AudioTrack { number: 2, start_lba: 75 * 185, sectors: 75 * 210, audio: true, ..Default::default() },
            AudioTrack { number: 3, start_lba: 75 * 400, sectors: 5000, audio: false, ..Default::default() },
        ];
        let album = Album {
            artist: "The Band".into(),
            tracks: vec![
                TrackMeta { number: 1, title: "Intro".into(), ..Default::default() },
                TrackMeta { number: 2, title: "Main".into(), artist: "Guest".into(), ..Default::default() },
            ],
            ..Default::default()
        };
        let files = vec!["01 - Intro.flac".into(), "02 - Main.flac".into()];
        let playlist = from_tracks(Some(&album), &tracks, &files);
        assert_eq!(
            playlist,
            "#EXTM3U\n\
             #EXTINF:185,The Band - Intro\n\
             01 - Intro.flac\n\
             #EXTINF:210,Guest - Main\n\
             02 - Main.flac\n"
        );
    }
}
