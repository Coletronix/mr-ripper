//! What gets ripped when the user changes nothing.
use crate::settings::Settings;
use mrr_core::{Disc, Stream, StreamKind, Title};

fn wanted(stream: &Stream, languages: &[String], original: &str, settings: &Settings) -> bool {
    if stream.commentary && !settings.keep_commentary {
        return false;
    }
    let language = mrr_core::lang::to_639_2(&stream.language);
    languages.is_empty()
        || language.is_empty()
        || language == "und"
        || language == original
        || languages.iter().any(|l| mrr_core::lang::to_639_2(l) == language)
}

/// The streams of a title kept by default: all video, and audio and subtitles in the chosen languages. The first audio
/// track is always kept, so a film never comes out silent. The lossy core of an HD track is already inside that track.
pub fn default_streams(title: &Title, settings: &Settings) -> Vec<u32> {
    let first_audio = title.streams.iter().find(|s| s.kind == StreamKind::Audio);
    let original = first_audio.map(|s| mrr_core::lang::to_639_2(&s.language)).unwrap_or_default();
    title
        .streams
        .iter()
        .filter(|s| match s.kind {
            StreamKind::Video => true,
            StreamKind::Audio if s.derived => false,
            StreamKind::Audio => Some(s.index) == first_audio.map(|f| f.index) || wanted(s, &settings.audio_languages, "", settings),
            StreamKind::Subtitle => wanted(s, &settings.subtitle_languages, if s.forced { &original } else { "" }, settings),
        })
        .map(|s| s.index)
        .collect()
}

/// The titles picked by default: the film, or every episode.
pub fn default_titles(disc: &Disc) -> Vec<u32> {
    let main: Vec<u32> = disc.titles.iter().filter(|t| t.main && t.duplicate_of.is_none()).map(|t| t.id).collect();
    if main.is_empty() { disc.main_title().map(|t| t.id).into_iter().collect() } else { main }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(index: u32, kind: StreamKind, language: &str) -> Stream {
        Stream { index, kind, language: language.into(), ..Default::default() }
    }

    #[test]
    fn first_audio_survives_a_language_filter() {
        let title = Title {
            streams: vec![
                stream(0, StreamKind::Video, ""),
                stream(1, StreamKind::Audio, "jpn"),
                stream(2, StreamKind::Audio, "eng"),
                stream(3, StreamKind::Audio, "fre"),
                stream(4, StreamKind::Subtitle, "eng"),
                stream(5, StreamKind::Subtitle, "fra"),
            ],
            ..Default::default()
        };
        let settings = Settings { audio_languages: vec!["en".into()], subtitle_languages: vec!["fre".into()], ..Default::default() };
        assert_eq!(default_streams(&title, &settings), [0, 1, 2, 5]);
        assert_eq!(default_streams(&title, &Settings::default()).len(), 6);
    }
}
