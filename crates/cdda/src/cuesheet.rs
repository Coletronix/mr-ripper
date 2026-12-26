//! CUE sheet writer for single-file disc images and per-track rips with gaps.

use mrr_core::{Album, AudioTrack};
use std::fmt::Write;

use crate::SECTORS_PER_SECOND;

/// How per-track rips represent index-0 pregaps in the generated CUE sheet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GapMode {
    /// EAC's default "noncompliant" multi-file layout: track N's pregap is appended to the end of
    /// track N-1's audio file (`INDEX 00` appears before the next `FILE` directive).
    #[default]
    AppendToPrevious,
    /// Track N's pregap is stored at the start of track N's own file (`INDEX 00 00:00:00`,
    /// `INDEX 01 <pregap>`).
    PrependToNext,
    /// Pregaps are omitted from audio files and declared via `PREGAP`.
    LeaveOut,
}

/// Convert a sector count or zero-based LBA to CUE `MM:SS:FF` (75 frames per second).
pub fn lba_to_msf(lba: u32) -> String {
    let total_secs = lba / SECTORS_PER_SECOND;
    let frames = lba % SECTORS_PER_SECOND;
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    format!("{mins:02}:{secs:02}:{frames:02}")
}

fn quote(s: &str) -> String {
    let cleaned = s.replace(['\r', '\n'], " ").replace('"', "'");
    format!("\"{}\"", cleaned.trim())
}

fn write_header(
    out: &mut String,
    album: Option<&Album>,
    catalog: Option<&str>,
    disc_id: Option<&str>,
) {
    if let Some(alb) = album {
        if !alb.genre.trim().is_empty() {
            let _ = writeln!(out, "REM GENRE {}", quote(&alb.genre));
        }
        if !alb.date.trim().is_empty() {
            let _ = writeln!(out, "REM DATE {}", alb.date.trim().replace(['\r', '\n'], ""));
        }
    }
    if let Some(id) = disc_id
        && !id.trim().is_empty()
    {
        let _ = writeln!(out, "REM DISCID {}", id.trim().replace(['\r', '\n'], ""));
    }
    let _ = writeln!(out, "REM COMMENT \"Mr. Ripper {}\"", env!("CARGO_PKG_VERSION"));

    let cat = catalog
        .filter(|c| !c.trim().is_empty())
        .or_else(|| album.map(|a| a.barcode.as_str()).filter(|c| c.len() == 13 && c.bytes().all(|b| b.is_ascii_digit())));
    if let Some(c) = cat {
        let digits: String = c.chars().filter(|ch| ch.is_ascii_digit()).collect();
        if digits.len() == 13 {
            let _ = writeln!(out, "CATALOG {digits}");
        }
    }

    if let Some(alb) = album {
        if !alb.artist.trim().is_empty() {
            let _ = writeln!(out, "PERFORMER {}", quote(&alb.artist));
        }
        if !alb.title.trim().is_empty() {
            let _ = writeln!(out, "TITLE {}", quote(&alb.title));
        }
    }
}

fn write_track_meta(out: &mut String, album: Option<&Album>, track: &AudioTrack) {
    let meta = album.and_then(|a| a.tracks.iter().find(|m| m.number == track.number));
    let title = meta
        .map(|m| m.title.as_str())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| (!track.title.trim().is_empty()).then_some(track.title.as_str()));
    let artist = meta
        .map(|m| m.artist.as_str())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| (!track.artist.trim().is_empty()).then_some(track.artist.as_str()))
        .or_else(|| album.map(|a| a.artist.as_str()).filter(|s| !s.trim().is_empty()));
    let isrc = track
        .isrc
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| meta.map(|m| m.isrc.as_str()).filter(|s| !s.trim().is_empty()));

    if let Some(t) = title {
        let _ = writeln!(out, "    TITLE {}", quote(t));
    }
    if let Some(a) = artist {
        let _ = writeln!(out, "    PERFORMER {}", quote(a));
    }
    if let Some(code) = isrc {
        let cleaned: String = code.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
        if !cleaned.is_empty() {
            let _ = writeln!(out, "    ISRC {cleaned}");
        }
    }
    if track.pre_emphasis {
        let _ = writeln!(out, "    FLAGS PRE");
    }
}

/// Generate a single-file CUE sheet pointing to one disc image file (`file_type` is e.g. `"WAVE"`).
///
/// Audio tracks are indexed relative to LBA 0 of the image. Data tracks are skipped and noted in a
/// `REM` comment.
pub fn single_file(
    album: Option<&Album>,
    tracks: &[AudioTrack],
    image_filename: &str,
    file_type: &str,
    catalog: Option<&str>,
    disc_id: Option<&str>,
) -> String {
    let mut out = String::new();
    write_header(&mut out, album, catalog, disc_id);
    let _ = writeln!(out, "FILE {} {file_type}", quote(image_filename));

    for track in tracks {
        if !track.audio {
            let _ = writeln!(out, "REM DATA TRACK {:02} OMITTED", track.number);
            continue;
        }
        let _ = writeln!(out, "  TRACK {:02} AUDIO", track.number);
        write_track_meta(&mut out, album, track);

        if track.pregap > 0 && track.start_lba >= track.pregap {
            let _ = writeln!(out, "    INDEX 00 {}", lba_to_msf(track.start_lba - track.pregap));
        }
        let _ = writeln!(out, "    INDEX 01 {}", lba_to_msf(track.start_lba));
    }
    out
}

/// Generate a per-track CUE sheet with gap handling.
///
/// `track_filenames` corresponds 1-to-1 with audio tracks in `tracks` (data tracks are skipped).
pub fn per_track(
    album: Option<&Album>,
    tracks: &[AudioTrack],
    track_filenames: &[String],
    file_type: &str,
    gap_mode: GapMode,
    catalog: Option<&str>,
    disc_id: Option<&str>,
) -> String {
    let mut out = String::new();
    write_header(&mut out, album, catalog, disc_id);

    let audio_tracks: Vec<&AudioTrack> = tracks.iter().filter(|t| t.audio).collect();
    if audio_tracks.is_empty() {
        return out;
    }

    match gap_mode {
        GapMode::AppendToPrevious => {
            for (idx, (track, filename)) in audio_tracks.iter().zip(track_filenames).enumerate() {
                if idx == 0 {
                    let _ = writeln!(out, "FILE {} {file_type}", quote(filename));
                    let _ = writeln!(out, "  TRACK {:02} AUDIO", track.number);
                    write_track_meta(&mut out, album, track);
                    if track.pregap > 0 {
                        let _ = writeln!(out, "    PREGAP {}", lba_to_msf(track.pregap));
                    }
                    let _ = writeln!(out, "    INDEX 01 00:00:00");
                } else {
                    let prev = audio_tracks[idx - 1];
                    if track.pregap > 0 && prev.sectors >= track.pregap {
                        // Track's index 00 lives at the tail of the previous track's file.
                        let _ = writeln!(out, "  TRACK {:02} AUDIO", track.number);
                        write_track_meta(&mut out, album, track);
                        let _ = writeln!(
                            out,
                            "    INDEX 00 {}",
                            lba_to_msf(prev.sectors - track.pregap)
                        );
                        let _ = writeln!(out, "FILE {} {file_type}", quote(filename));
                        let _ = writeln!(out, "    INDEX 01 00:00:00");
                    } else {
                        let _ = writeln!(out, "FILE {} {file_type}", quote(filename));
                        let _ = writeln!(out, "  TRACK {:02} AUDIO", track.number);
                        write_track_meta(&mut out, album, track);
                        let _ = writeln!(out, "    INDEX 01 00:00:00");
                    }
                }
            }
        }
        GapMode::PrependToNext => {
            for (track, filename) in audio_tracks.iter().zip(track_filenames) {
                let _ = writeln!(out, "FILE {} {file_type}", quote(filename));
                let _ = writeln!(out, "  TRACK {:02} AUDIO", track.number);
                write_track_meta(&mut out, album, track);
                if track.pregap > 0 {
                    let _ = writeln!(out, "    INDEX 00 00:00:00");
                    let _ = writeln!(out, "    INDEX 01 {}", lba_to_msf(track.pregap));
                } else {
                    let _ = writeln!(out, "    INDEX 01 00:00:00");
                }
            }
        }
        GapMode::LeaveOut => {
            for (track, filename) in audio_tracks.iter().zip(track_filenames) {
                let _ = writeln!(out, "FILE {} {file_type}", quote(filename));
                let _ = writeln!(out, "  TRACK {:02} AUDIO", track.number);
                write_track_meta(&mut out, album, track);
                if track.pregap > 0 {
                    let _ = writeln!(out, "    PREGAP {}", lba_to_msf(track.pregap));
                }
                let _ = writeln!(out, "    INDEX 01 00:00:00");
            }
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use mrr_core::TrackMeta;

    fn sample_album() -> Album {
        Album {
            title: "Demo Album".into(),
            artist: "Demo Artist".into(),
            date: "2024".into(),
            genre: "Rock".into(),
            barcode: "0123456789012".into(),
            tracks: vec![
                TrackMeta { number: 1, title: "First".into(), isrc: "USAAA2400001".into(), ..Default::default() },
                TrackMeta { number: 2, title: "Second".into(), ..Default::default() },
            ],
            ..Default::default()
        }
    }

    fn sample_tracks() -> Vec<AudioTrack> {
        vec![
            AudioTrack {
                number: 1,
                start_lba: 33,
                sectors: 10_000,
                pregap: 33,
                pre_emphasis: true,
                audio: true,
                ..Default::default()
            },
            AudioTrack {
                number: 2,
                start_lba: 10_033,
                sectors: 12_000,
                pregap: 150,
                audio: true,
                ..Default::default()
            },
        ]
    }

    #[test]
    fn msf_conversion() {
        assert_eq!(lba_to_msf(0), "00:00:00");
        assert_eq!(lba_to_msf(75), "00:01:00");
        assert_eq!(lba_to_msf(4500 + 75 + 33), "01:01:33");
    }

    #[test]
    fn single_file_cue_contains_indices_and_metadata() {
        let cue = single_file(
            Some(&sample_album()),
            &sample_tracks(),
            "Demo Album.wav",
            "WAVE",
            None,
            Some("b60d770f"),
        );
        assert!(cue.contains("CATALOG 0123456789012"));
        assert!(cue.contains("REM DISCID b60d770f"));
        assert!(cue.contains("FILE \"Demo Album.wav\" WAVE"));
        assert!(cue.contains("FLAGS PRE"));
        assert!(cue.contains("INDEX 00 00:00:00"));
        assert!(cue.contains("INDEX 01 00:00:33"));
        assert!(cue.contains("INDEX 00 02:11:58"));
        assert!(cue.contains("INDEX 01 02:13:58"));
    }

    #[test]
    fn per_track_append_to_previous_places_index00_before_next_file() {
        let files = vec!["01 - First.flac".into(), "02 - Second.flac".into()];
        let cue = per_track(
            Some(&sample_album()),
            &sample_tracks(),
            &files,
            "WAVE",
            GapMode::AppendToPrevious,
            None,
            None,
        );
        let idx00_pos = cue.find("INDEX 00 02:11:25").expect("index 00 present");
        let file2_pos = cue.find("FILE \"02 - Second.flac\" WAVE").expect("file 2 present");
        assert!(idx00_pos < file2_pos);
    }
}
