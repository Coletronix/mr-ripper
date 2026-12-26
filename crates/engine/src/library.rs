//! What a media server keeps beside a film: a description and pictures, under the names Jellyfin uses.
use crate::film::{Film, tmdb::Tmdb};
use mrr_core::{CancelToken, Result};
use std::fmt::Write;
use std::path::{Path, PathBuf};

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            // Not allowed in XML in any form.
            c if c < ' ' && !matches!(c, '\n' | '\t') => {}
            c => out.push(c),
        }
    }
    out
}

/// The contents of `movie.nfo`. Jellyfin looks up what is not in there, and never corrects what is. So without TMDB's
/// description only the film's numbers are written: they are certain, and Jellyfin finds the rest by them.
pub fn nfo(film: &Film) -> String {
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"utf-8\" standalone=\"yes\"?>\n<movie>\n");
    let mut tag = |name: &str, value: &str| {
        if !value.trim().is_empty() {
            let _ = writeln!(out, "  <{name}>{}</{name}>", escape(value.trim()));
        }
    };
    if film.plot.is_empty() {
        tag("lockdata", "false");
        tag("imdbid", &film.imdb);
        tag("tmdbid", &film.tmdb.to_string());
        out.push_str("</movie>\n");
        return out;
    }
    tag("plot", &film.plot);
    tag("lockdata", "false");
    tag("title", &film.title);
    tag("originaltitle", &film.original_title);
    for id in &film.trailers {
        tag("trailer", &format!("plugin://plugin.video.youtube/play/?video_id={id}"));
    }
    if film.rating > 0.0 {
        tag("rating", format!("{:.3}", film.rating).trim_end_matches('0').trim_end_matches('.'));
    }
    tag("year", film.year());
    tag("mpaa", &film.age_rating);
    tag("imdbid", &film.imdb);
    tag("tmdbid", &film.tmdb.to_string());
    tag("premiered", &film.released);
    tag("releasedate", &film.released);
    if film.minutes > 0 {
        tag("runtime", &film.minutes.to_string());
    }
    tag("tagline", &film.tagline);
    for (name, values) in [("country", &film.countries), ("genre", &film.genres), ("studio", &film.studios), ("tag", &film.tags)] {
        for value in values {
            tag(name, value);
        }
    }
    tag("id", &film.imdb);
    if !film.collection.is_empty() {
        let _ = writeln!(out, "  <set>\n    <name>{}</name>\n  </set>", escape(&film.collection));
    }
    out.push_str("</movie>\n");
    out
}

/// Writes a file that is not there yet, and never half of it.
fn put(path: &Path, data: &[u8]) -> Result<()> {
    let part = path.with_extension("part");
    let written = std::fs::write(&part, data).and_then(|()| std::fs::rename(&part, path));
    if written.is_err() {
        std::fs::remove_file(&part).ok();
    }
    Ok(written?)
}

/// Puts the description, and pictures if there is a source for them, into a film's folder. What is there already stays as it is: it may be the user's own
/// choice. Returns what was written and what went wrong with the rest.
pub fn describe(tmdb: Option<&Tmdb>, film: &Film, folder: &Path, cancel: &CancelToken) -> Result<(Vec<PathBuf>, Vec<String>)> {
    let (mut written, mut trouble) = (Vec::new(), Vec::new());
    let missing = |name: &str| Some(folder.join(name)).filter(|path| !path.exists());
    if let Some(path) = missing("movie.nfo") {
        put(&path, nfo(film).as_bytes())?;
        written.push(path);
    }
    let Some(tmdb) = tmdb else { return Ok((written, trouble)) };
    // The wide picture serves as background and as thumbnail.
    let pictures: [(&Option<String>, &[&str]); 3] =
        [(&film.poster, &["folder.jpg"]), (&film.backdrop, &["backdrop.jpg", "landscape.jpg"]), (&film.logo, &["logo.png"])];
    for (source, names) in pictures {
        cancel.check()?;
        let targets: Vec<PathBuf> = names.iter().filter_map(|name| missing(name)).collect();
        let Some(source) = source.as_ref().filter(|_| !targets.is_empty()) else { continue };
        match tmdb.picture(source) {
            Ok(data) => {
                for path in targets {
                    put(&path, &data)?;
                    written.push(path);
                }
            }
            Err(error) => trouble.push(format!("{}: {error}", names[0])),
        }
    }
    Ok((written, trouble))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::film::tmdb::tests::server;

    #[test]
    fn writes_what_is_missing_only() {
        let (tmdb, _) = server();
        let film = tmdb.film(77).unwrap();
        let dir = std::env::temp_dir().join(format!("mrr-library-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("folder.jpg"), "my own").unwrap();
        let (written, trouble) = describe(Some(&tmdb), &film, &dir, &CancelToken::new()).unwrap();
        let names: Vec<_> = written.iter().map(|p| p.file_name().unwrap().to_str().unwrap()).collect();
        assert_eq!(names, ["movie.nfo", "backdrop.jpg", "landscape.jpg"]);
        assert_eq!(trouble.len(), 1, "the logo is not on the server: {trouble:?}");
        assert_eq!(std::fs::read(dir.join("folder.jpg")).unwrap(), b"my own");
        assert_eq!(std::fs::read(dir.join("landscape.jpg")).unwrap(), b"backdrop");
        let text = std::fs::read_to_string(dir.join("movie.nfo")).unwrap();
        for part in ["<plot>Dinosaurs &amp; &lt;people&gt;.</plot>", "<tmdbid>77</tmdbid>", "<mpaa>PG-13</mpaa>", "<rating>6.5</rating>", "<name>World Collection</name>", "<year>2018</year>", "<tag>island</tag>", "video_id=abc<"] {
            assert!(text.contains(part), "{part} is not in {text}");
        }
        let (again, _) = describe(Some(&tmdb), &film, &dir, &CancelToken::new()).unwrap();
        assert!(again.is_empty());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 4, "nothing half-written stays");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn without_a_description_only_the_numbers_are_written() {
        let film = Film { tmdb: 77, imdb: "tt0000077".into(), title: "World".into(), released: "2018".into(), minutes: 128, ..Default::default() };
        let text = nfo(&film);
        assert!(text.contains("<tmdbid>77</tmdbid>") && text.contains("<imdbid>tt0000077</imdbid>") && text.ends_with("</movie>\n"), "{text}");
        assert!(!text.contains("World") && !text.contains("2018"), "Jellyfin would keep these: {text}");
    }
}
