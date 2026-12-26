//! File names for rips, from the user's templates.
use crate::naming::{Vars, render_path};
use crate::settings::Settings;
use mrr_core::{Album, AudioTrack, Disc, DiscKind, Title};
use std::path::{Path, PathBuf};

fn or<'a>(value: &'a str, fallback: &'a str) -> &'a str {
    if value.trim().is_empty() { fallback } else { value }
}

/// A disc the way files are named after it: "Film (2020) - Bluray.mkv".
pub fn source(kind: DiscKind) -> &'static str {
    match kind {
        DiscKind::BluRay => "Bluray",
        DiscKind::UltraHd => "4K",
        other => other.label(),
    }
}

/// The paths (under the output folder, no extension) of titles ripped together. A single title is a film. Of several,
/// one film with other titles has extras; without a film, or with many, they are episodes.
pub fn video_stems(settings: &Settings, disc: &Disc, titles: &[&Title], name: &str, year: &str) -> Vec<String> {
    let films = titles.iter().filter(|t| t.main).count();
    let mut extras = 0;
    let stem = |template: &str, title: &Title, number: usize| video_stem(template, disc, title, name, year, number);
    titles
        .iter()
        .enumerate()
        .map(|(index, title)| match (titles.len(), films) {
            (1, _) => stem(&settings.movie_template, title, 1),
            (_, 1) if title.main => stem(&settings.movie_template, title, 1),
            (_, 1) => {
                extras += 1;
                stem(&settings.extra_template, title, extras)
            }
            _ => stem(&settings.episode_template, title, index + 1),
        })
        .collect()
}

fn video_stem(template: &str, disc: &Disc, title: &Title, name: &str, year: &str, number: usize) -> String {
    let base = or(name, or(&disc.name, disc.kind.label()));
    let vars = Vars::new()
        .set("name", with_year(base, year))
        .set("film", base)
        .set("year", year.trim())
        .set("label", disc.label.clone())
        .set("title", title.name.clone())
        .set("kind", disc.kind.label())
        .set("source", source(disc.kind))
        .num("title_no", number as u64)
        .num("title_id", u64::from(title.id));
    render_path(Path::new(""), template, &vars, None).to_string_lossy().into_owned()
}

/// "Film (2020)", the way media servers like it, or just the name.
pub fn with_year(name: &str, year: &str) -> String {
    if year.trim().is_empty() { name.trim().to_owned() } else { format!("{} ({})", name.trim(), year.trim()) }
}

pub fn album_vars(album: &Album, disc: &Disc) -> Vars {
    Vars::new()
        .set("artist", or(&album.artist, "Unknown Artist"))
        .set("album", or(&album.title, or(&disc.name, "Unknown Album")))
        .set("year", album.date.get(..4).unwrap_or(""))
        .set("genre", album.genre.clone())
        .num("disc", u64::from(album.disc_number.max(1)))
}

pub fn track_title(album: &Album, track: &AudioTrack) -> String {
    let meta = album.tracks.iter().find(|m| m.number == track.number);
    let title = meta.map_or("", |m| m.title.as_str());
    or(title, or(&track.title, &format!("Track {:02}", track.number))).to_owned()
}

pub fn track_path(settings: &Settings, out_dir: &Path, album: &Album, disc: &Disc, track: &AudioTrack, extension: &str) -> PathBuf {
    let meta = album.tracks.iter().find(|m| m.number == track.number);
    let vars = album_vars(album, disc)
        .set("title", track_title(album, track))
        .set("track_artist", or(meta.map_or("", |m| m.artist.as_str()), or(&album.artist, "Unknown Artist")))
        .num("track", u64::from(track.number));
    render_path(out_dir, &settings.music_template, &vars, Some(extension))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Names;
    use mrr_core::TrackMeta;

    #[test]
    fn film_and_episode_names() {
        let settings = Settings::default();
        let disc = Disc { name: "Some Film".into(), ..Default::default() };
        let title = Title { id: 7, ..Default::default() };
        let stems = |settings: &Settings, disc: &Disc, titles: &[&Title], name: &str, year: &str| -> Vec<String> {
            video_stems(settings, disc, titles, name, year).into_iter().map(|s| s.replace('\\', "/")).collect()
        };
        assert_eq!(stems(&settings, &disc, &[&title], "Some Film", "2026"), ["Some Film (2026)/Some Film (2026)"]);
        assert_eq!(stems(&settings, &disc, &[&title; 3], "", "")[2], "Some Film/Some Film - 03");
    }

    #[test]
    fn jellyfin_names() {
        let settings = Settings { movie_template: Names::Jellyfin.film().into(), ..Default::default() };
        assert_eq!(settings.names(), Some(Names::Jellyfin));
        let film = Title { main: true, ..Default::default() };
        let extra = Title::default();
        let stems = |kind, titles: &[&Title], name: &str| -> Vec<String> {
            let disc = Disc { kind, ..Default::default() };
            video_stems(&settings, &disc, titles, name, "2018").into_iter().map(|s| s.replace('\\', "/")).collect()
        };
        assert_eq!(stems(DiscKind::Dvd, &[&film], "World: Part 2"), ["World - Part 2 (2018)/World - Part 2 (2018) - DVD"]);
        assert_eq!(
            stems(DiscKind::BluRay, &[&extra, &film, &extra], "World"),
            ["World (2018)/Extras/World - Extra 01", "World (2018)/World (2018) - Bluray", "World (2018)/Extras/World - Extra 02"]
        );
        assert_eq!(stems(DiscKind::UltraHd, &[&film], "World"), ["World (2018)/World (2018) - 4K"]);
        assert_eq!(stems(DiscKind::Dvd, &[&film, &film], "World")[1], "World (2018)/World (2018) - 02", "episodes");
    }

    #[test]
    fn track_names_fall_back() {
        let settings = Settings::default();
        let track = AudioTrack { number: 4, ..Default::default() };
        let mut album = Album::default();
        let path = track_path(&settings, Path::new("/m"), &album, &Disc::default(), &track, "flac");
        assert_eq!(path, Path::new("/m/Unknown Artist/Unknown Album/04 - Track 04.flac"));
        album.artist = "AC/DC".into();
        album.title = "Live".into();
        album.tracks = vec![TrackMeta { number: 4, title: "../../etc".into(), ..Default::default() }];
        let path = track_path(&settings, Path::new("/m"), &album, &Disc::default(), &track, "flac");
        assert_eq!(path.components().count(), Path::new("/m/a/b/c").components().count(), "{path:?} left its folder");
    }
}
