//! What a media server keeps beside a film: a description and pictures, under the names Jellyfin,
//! Kodi, and Emby use. Works automatically without any login or API key via TMDB (with Wikidata,
//! Wikipedia, and IMDb fallback), saving `movie.nfo`, `folder.jpg`, `backdrop.jpg`, `landscape.jpg`,
//! and `logo.png`.
use crate::film::{Database, Film};
use mrr_core::{CancelToken, Result};
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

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

fn write_tag(out: &mut String, name: &str, value: &str) {
    if !value.trim().is_empty() {
        let _ = writeln!(out, "  <{name}>{}</{name}>", escape(value.trim()));
    }
}

fn date_added_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format_utc_timestamp(secs)
}

fn format_utc_timestamp(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (hour, min, sec) = (rem / 3_600, (rem % 3_600) / 60, rem % 60);
    // Howard Hinnant's civil-from-days conversion (days since 1970-01-01).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{min:02}:{sec:02}")
}

/// The contents of `movie.nfo`. When descriptive metadata has been fetched (via TMDB or the
/// Wikidata/Wikipedia/IMDb fallback), writes full Jellyfin/Kodi/Emby tags; otherwise writes only
/// the provider IDs so media servers can still match the film accurately.
pub fn nfo(film: &Film) -> String {
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"utf-8\" standalone=\"yes\"?>\n<movie>\n");
    if !film.has_details() {
        write_tag(&mut out, "lockdata", "false");
        write_tag(&mut out, "imdbid", &film.imdb);
        if film.tmdb > 0 {
            write_tag(&mut out, "tmdbid", &film.tmdb.to_string());
        }
        out.push_str("</movie>\n");
        return out;
    }
    write_tag(&mut out, "plot", &film.plot);
    write_tag(&mut out, "lockdata", "false");
    write_tag(&mut out, "dateadded", &date_added_now());
    write_tag(&mut out, "title", &film.title);
    let original_title = if film.original_title.trim().is_empty() { film.title.as_str() } else { film.original_title.as_str() };
    write_tag(&mut out, "originaltitle", original_title);
    for id in &film.trailers {
        write_tag(&mut out, "trailer", &format!("plugin://plugin.video.youtube/play/?video_id={id}"));
    }
    if film.rating > 0.0 {
        write_tag(&mut out, "rating", format!("{:.3}", film.rating).trim_end_matches('0').trim_end_matches('.'));
    }
    write_tag(&mut out, "year", film.year());
    write_tag(&mut out, "mpaa", &film.age_rating);
    write_tag(&mut out, "imdbid", &film.imdb);
    if film.tmdb > 0 {
        write_tag(&mut out, "tmdbid", &film.tmdb.to_string());
        let _ = writeln!(out, "  <uniqueid type=\"tmdb\" default=\"true\">{}</uniqueid>", film.tmdb);
    }
    if !film.imdb.trim().is_empty() {
        let _ = writeln!(out, "  <uniqueid type=\"imdb\">{}</uniqueid>", escape(film.imdb.trim()));
    }
    write_tag(&mut out, "premiered", &film.released);
    write_tag(&mut out, "releasedate", &film.released);
    if film.minutes > 0 {
        write_tag(&mut out, "runtime", &film.minutes.to_string());
    }
    write_tag(&mut out, "tagline", &film.tagline);
    for (name, values) in [
        ("country", &film.countries),
        ("genre", &film.genres),
        ("director", &film.directors),
        ("studio", &film.studios),
        ("tag", &film.tags),
    ] {
        for value in values {
            write_tag(&mut out, name, value);
        }
    }
    for actor in &film.actors {
        if !actor.trim().is_empty() {
            let _ = writeln!(out, "  <actor>\n    <name>{}</name>\n  </actor>", escape(actor.trim()));
        }
    }
    if !film.imdb.trim().is_empty() {
        write_tag(&mut out, "id", &film.imdb);
    } else if film.tmdb > 0 {
        write_tag(&mut out, "id", &film.tmdb.to_string());
    }
    if !film.collection.is_empty() {
        let _ = writeln!(out, "  <set>\n    <name>{}</name>\n  </set>", escape(&film.collection));
    }
    out.push_str("</movie>\n");
    out
}

/// Writes a file that is not there yet, and never half of it. False if it has come to be there in the meantime.
fn put(path: &Path, data: &[u8]) -> Result<bool> {
    static NUMBER: AtomicU32 = AtomicU32::new(0);
    // Another rip of the same film may be writing the same one.
    let part = path.with_file_name(format!(".mr-ripper-{}-{}.part", std::process::id(), NUMBER.fetch_add(1, Ordering::Relaxed)));
    let written = std::fs::File::create(&part)
        .and_then(|mut file| {
            use std::io::Write as _;
            file.write_all(data)?;
            file.sync_all()
        })
        .and_then(|()| crate::naming::rename_new(&part, path));
    if written.is_err() {
        std::fs::remove_file(&part).ok();
    }
    match written {
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        other => Ok(other.map(|()| true)?),
    }
}

/// Puts `movie.nfo` and artwork (poster `folder.jpg`, plus `backdrop.jpg`/`landscape.jpg`/`logo.png`
/// when available) into a film's folder. Existing files are never overwritten.
pub fn describe(database: &Database, film: &Film, folder: &Path, cancel: &CancelToken) -> Result<(Vec<PathBuf>, Vec<String>)> {
    describe_named(database, film, folder, None, cancel)
}

/// Like [`describe`], but when `flat_stem` is `Some(stem)` (a custom template without a dedicated
/// movie subfolder), writes `<stem>.nfo` and `<stem>-poster.jpg` so sibling movies in the same
/// folder do not collide.
pub fn describe_named(
    database: &Database,
    film: &Film,
    folder: &Path,
    flat_stem: Option<&str>,
    cancel: &CancelToken,
) -> Result<(Vec<PathBuf>, Vec<String>)> {
    let (mut written, mut trouble) = (Vec::new(), Vec::new());
    let missing = |name: &str| Some(folder.join(name)).filter(|path| !path.exists());
    let nfo_name = match flat_stem {
        Some(stem) => format!("{stem}.nfo"),
        None => "movie.nfo".to_owned(),
    };
    if let Some(path) = missing(&nfo_name) {
        if put(&path, nfo(film).as_bytes())? {
            written.push(path);
        }
    }
    let poster_names: Vec<String> = match flat_stem {
        Some(stem) => vec![format!("{stem}-poster.jpg")],
        None => vec!["folder.jpg".to_owned()],
    };
    let backdrop_names: Vec<String> = match flat_stem {
        Some(stem) => vec![format!("{stem}-fanart.jpg")],
        None => vec!["backdrop.jpg".to_owned(), "landscape.jpg".to_owned()],
    };
    let logo_names: Vec<String> = match flat_stem {
        Some(stem) => vec![format!("{stem}-clearlogo.png")],
        None => vec!["logo.png".to_owned()],
    };
    let pictures: [(&Option<String>, &[String]); 3] = [
        (&film.poster, &poster_names),
        (&film.backdrop, &backdrop_names),
        (&film.logo, &logo_names),
    ];
    for (source, names) in pictures {
        cancel.check()?;
        let targets: Vec<PathBuf> = names.iter().filter_map(|name| missing(name)).collect();
        let Some(source) = source.as_ref().filter(|_| !targets.is_empty()) else { continue };
        match database.picture(source) {
            Ok(data) => {
                for path in targets {
                    if put(&path, &data)? {
                        written.push(path);
                    }
                }
            }
            Err(error) => trouble.push(format!("{}: {error}", names[0])),
        }
    }
    crate::game::sync_dir(folder);
    Ok((written, trouble))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::film::tmdb::tests::{BACKDROP, server};

    #[test]
    fn writes_what_is_missing_only() {
        let (tmdb, _) = server();
        let film = tmdb.film(77).unwrap();
        let dir = std::env::temp_dir().join(format!("mrr-library-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("folder.jpg"), "my own").unwrap();
        let (written, trouble) = describe(&Database::Tmdb(tmdb), &film, &dir, &CancelToken::new()).unwrap();
        let names: Vec<_> = written.iter().map(|p| p.file_name().unwrap().to_str().unwrap()).collect();
        assert_eq!(names, ["movie.nfo", "backdrop.jpg", "landscape.jpg"]);
        assert_eq!(trouble.len(), 1, "the logo is not on the server: {trouble:?}");
        assert_eq!(std::fs::read(dir.join("folder.jpg")).unwrap(), b"my own");
        assert_eq!(std::fs::read(dir.join("landscape.jpg")).unwrap(), BACKDROP.as_bytes());
        let text = std::fs::read_to_string(dir.join("movie.nfo")).unwrap();
        for part in [
            "<plot>Dinosaurs &amp; &lt;people&gt;.</plot>",
            "<dateadded>",
            "<tmdbid>77</tmdbid>",
            "<mpaa>PG-13</mpaa>",
            "<rating>6.5</rating>",
            "<name>World Collection</name>",
            "<year>2018</year>",
            "<tag>island</tag>",
            "<director>Jane Director</director>",
            "<name>Lead Actor</name>",
            "video_id=abc<",
        ] {
            assert!(text.contains(part), "{part} is not in {text}");
        }
        let (again, _) = describe(&Database::Wikidata(Default::default()), &film, &dir, &CancelToken::new()).unwrap();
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

    #[test]
    fn dateadded_format_and_id_fallback() {
        assert_eq!(format_utc_timestamp(0), "1970-01-01 00:00:00");
        assert_eq!(format_utc_timestamp(1_709_210_096), "2024-02-29 12:34:56");
        let film = Film { tmdb: 99, title: "No Imdb".into(), plot: "Some plot.".into(), ..Default::default() };
        let text = nfo(&film);
        assert!(text.contains("<originaltitle>No Imdb</originaltitle>"), "{text}");
        assert!(text.contains("<id>99</id>"), "{text}");
    }
}
