//! Finding out which film a disc holds, so that Jellyfin, Kodi and Plex show its details and artwork automatically.
//!
//! Uses The Movie Database (TMDB) out of the box with a built-in API key (or a custom TMDB key when configured),
//! and falls back to Wikidata, Wikipedia and IMDb public artwork if TMDB is unavailable.
pub mod tmdb;
pub mod wikidata;

use mrr_core::Result;
use std::time::Duration;
use tmdb::Tmdb;
use wikidata::Wikidata;

/// How far the film on a disc may be from the length a database gives.
const NEAR: Duration = Duration::from_secs(5 * 60);

/// A film as media servers want it described.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Film {
    pub tmdb: u64,
    pub imdb: String,
    pub title: String,
    pub original_title: String,
    pub plot: String,
    pub tagline: String,
    /// "2018-06-06"
    pub released: String,
    pub minutes: u32,
    pub rating: f32,
    /// The age rating in the United States: "PG-13".
    pub age_rating: String,
    pub collection: String,
    pub genres: Vec<String>,
    pub directors: Vec<String>,
    pub actors: Vec<String>,
    pub studios: Vec<String>,
    pub countries: Vec<String>,
    pub tags: Vec<String>,
    /// YouTube ids.
    pub trailers: Vec<String>,
    /// Poster path on TMDB's image server (starts with `/`) or a full `https://` image URL.
    pub poster: Option<String>,
    pub backdrop: Option<String>,
    pub logo: Option<String>,
}

impl Film {
    pub fn year(&self) -> &str {
        self.released.get(..4).unwrap_or("")
    }

    /// True when descriptive fields beyond bare database IDs have been populated.
    pub fn has_details(&self) -> bool {
        !self.plot.is_empty()
            || !self.tagline.is_empty()
            || self.rating > 0.0
            || !self.genres.is_empty()
            || !self.directors.is_empty()
            || !self.actors.is_empty()
            || !self.studios.is_empty()
    }
}

/// A search result: enough to tell films of one name apart.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Candidate {
    pub tmdb: u64,
    pub title: String,
    pub year: String,
}

/// A film with everything a disc is compared with.
#[derive(Clone, Debug, Default)]
pub(crate) struct Known {
    pub(crate) film: Film,
    /// All it is called.
    pub(crate) names: Vec<String>,
    /// More than one when there are several cuts.
    pub(crate) minutes: Vec<u32>,
}

impl From<Film> for Known {
    fn from(film: Film) -> Self {
        Self { names: vec![film.title.clone(), film.original_title.clone()], minutes: vec![film.minutes], film }
    }
}

impl Known {
    pub(crate) fn fits(&self, length: Duration) -> bool {
        // PAL discs play at 25 fps (4% faster than 24 fps NTSC), and Wikidata sometimes records
        // the PAL runtime for a film whose NTSC disc is 4% longer. Keep the reverse-PAL slack
        // tight (2 min) so an ordinary shorter cut cannot stretch to match an extended cut.
        const REVERSE_PAL_NEAR: Duration = Duration::from_secs(2 * 60);
        self.minutes.iter().filter(|&&minutes| minutes > 0).any(|&minutes| {
            let known = Duration::from_secs(u64::from(minutes) * 60);
            let fast = known.mul_f64(24.0 / 25.0);
            let slow = known.mul_f64(25.0 / 24.0);
            known.abs_diff(length) <= NEAR
                || fast.abs_diff(length) <= NEAR
                || slow.abs_diff(length) <= REVERSE_PAL_NEAR
        })
    }
}

/// Where films are looked up.
#[derive(Clone, Debug)]
pub enum Database {
    /// TMDB first (built-in key), falling back to Wikidata, Wikipedia and IMDb if TMDB is unavailable or leaves doubt.
    Auto { tmdb: Tmdb, fallback: Wikidata },
    Wikidata(Wikidata),
    Tmdb(Tmdb),
}

impl Database {
    /// Searches, and says which film it is when that is beyond doubt: the length has to fit as well as the name.
    pub fn identify(&self, name: &str, year: &str, length: Duration) -> Result<(Vec<Candidate>, Option<Film>)> {
        match self {
            Self::Auto { tmdb, fallback } => match tmdb.identify(name, year, length) {
                Ok((found, Some(film))) => Ok((found, Some(film))),
                // Wikidata knows the lengths of several cuts, TMDB only one. TMDB still has the better description.
                Ok((found, None)) if !found.is_empty() => {
                    let film = fallback.identify(name, year, length).ok().and_then(|(_, film)| film);
                    Ok((found, film.map(|film| tmdb.film(film.tmdb).unwrap_or(film))))
                }
                Ok(empty) => fallback
                    .identify(name, year, length)
                    .ok()
                    .filter(|(found, film)| !found.is_empty() || film.is_some())
                    .map_or(Ok(empty), Ok),
                Err(tmdb_err) => fallback.identify(name, year, length).or(Err(tmdb_err)),
            },
            Self::Wikidata(database) => database.identify(name, year, length),
            Self::Tmdb(database) => database.identify(name, year, length),
        }
    }

    /// The film with this number at TMDB, which both know.
    pub fn film(&self, id: u64) -> Result<Film> {
        match self {
            Self::Auto { tmdb, fallback } => tmdb.film(id).or_else(|tmdb_err| fallback.film(id).or(Err(tmdb_err))),
            Self::Wikidata(database) => database.film(id),
            Self::Tmdb(database) => database.film(id),
        }
    }

    /// The TMDB client, when TMDB is active (built-in or user-supplied key).
    pub fn tmdb(&self) -> Option<&Tmdb> {
        match self {
            Self::Auto { tmdb, .. } | Self::Tmdb(tmdb) => Some(tmdb),
            Self::Wikidata(_) => None,
        }
    }

    /// Download a poster, backdrop, or logo from either TMDB or a direct public image URL.
    pub fn picture(&self, path: &str) -> Result<Vec<u8>> {
        match self {
            Self::Auto { tmdb, .. } | Self::Tmdb(tmdb) if !path.starts_with("http://") && !path.starts_with("https://") => tmdb.picture(path),
            // A TMDB path kept from when a key was set: TMDB's image server needs no key.
            _ if path.starts_with('/') => fetch_picture(&format!("https://image.tmdb.org/t/p/original{path}")),
            _ => fetch_picture(path),
        }
    }
}

/// Download a verified image (`JPEG`, `PNG`, or `WebP`) from an allowed public artwork URL.
pub(crate) fn fetch_picture(url: &str) -> Result<Vec<u8>> {
    if !allowed_picture_url(url) {
        return Err(mrr_core::Error::other(format!("refused untrusted artwork URL: {url}")));
    }
    let failed = |error: ureq::Error| mrr_core::Error::other(format!("artwork did not arrive: {error}"));
    let mut response = agent().get(url).call().map_err(failed)?;
    if response.status().as_u16() != 200 {
        return Err(mrr_core::Error::other(format!("artwork server answered with error {}", response.status().as_u16())));
    }
    let bytes = response.body_mut().with_config().limit(60 << 20).read_to_vec().map_err(failed)?;
    if !looks_like_image(&bytes) {
        return Err(mrr_core::Error::malformed("artwork response was not a valid JPEG, PNG, or WebP image"));
    }
    Ok(bytes)
}

fn allowed_picture_url(url: &str) -> bool {
    if let Some(rest) = url.strip_prefix("https://") {
        let host = rest.split(['/', ':', '?']).next().unwrap_or("").to_ascii_lowercase();
        return matches!(host.as_str(), "m.media-amazon.com" | "upload.wikimedia.org" | "image.tmdb.org");
    }
    if cfg!(test)
        && let Some(rest) = url.strip_prefix("http://")
    {
        let host = rest.split(['/', ':', '?']).next().unwrap_or("");
        return matches!(host, "127.0.0.1" | "localhost");
    }
    false
}

fn looks_like_image(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xFF, 0xD8, 0xFF])
        || bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || (bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP")
}

fn agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .tls_config(mrr_cdda::tls())
        .timeout_global(Some(Duration::from_secs(30)))
        .timeout_connect(Some(Duration::from_secs(8)))
        .user_agent(concat!("MrRipper/", env!("CARGO_PKG_VERSION"), " (https://github.com/Coletronix/mr-ripper)"))
        .http_status_as_error(false)
        .build();
    ureq::Agent::new_with_config(config)
}

/// Letters and digits only, and no small words, so that "The World: Part 2" and "WORLD PART 2" are the same.
pub(crate) fn plain(text: &str) -> String {
    let words = text.split_whitespace().map(|word| word.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect::<String>());
    words.filter(|word| !matches!(word.as_str(), "the" | "a" | "an" | "and")).collect()
}

/// Looser comparison for disc labels that drop possessives ("Assassin Creed" vs "Assassin's Creed"),
/// spell out abbreviations ("Volume" vs "Vol."), or omit structural words ("Chapter", "Episode", "Part").
fn plain_loose(text: &str) -> String {
    text.split(|c: char| !c.is_alphanumeric() && c != '\'' && c != '\u{2019}')
        .filter(|w| !w.is_empty())
        .map(|w| {
            let lower = w.to_lowercase();
            let stripped = lower.strip_suffix("'s").or_else(|| lower.strip_suffix("\u{2019}s")).unwrap_or(&lower);
            let clean: String = stripped.chars().filter(|c| c.is_alphanumeric()).collect();
            if clean == "volume" { "vol".to_owned() } else { clean }
        })
        .filter(|w| !w.is_empty() && !matches!(w.as_str(), "the" | "a" | "an" | "and" | "chapter" | "episode" | "part"))
        .collect()
}

/// The subtitle part of a title ("Star Wars: The Force Awakens" -> "The Force Awakens").
fn subtitle(title: &str) -> Option<&str> {
    title.split_once(':').or_else(|| title.split_once(" - ")).map(|(_, sub)| sub.trim()).filter(|s| !s.is_empty())
}

/// Of the films with the right length, the one with the same name, or the only one whose name goes on from there: labels
/// are often cut short. Two of the same name leave it to the user.
fn choose(mut known: Vec<Known>, name: &str, length: Duration) -> Option<Film> {
    let wanted = plain(name);
    if wanted.is_empty() {
        return None;
    }
    let wanted_loose = plain_loose(name);
    let base = wanted.trim_end_matches(|c: char| c.is_ascii_digit());
    // The first film of a series, seen before the lengths narrow the search down: a sequel comes out after it.
    let first_year = known.iter().find(|film| film.names.iter().any(|n| plain(n) == base)).map(|film| film.film.year().to_owned());
    known.retain(|film| film.fits(length));
    let same = |film: &Known| film.names.iter().any(|name| plain(name) == wanted);
    let longer = |film: &Known| film.names.iter().any(|name| plain(name).starts_with(&wanted));
    let only = |test: &dyn Fn(&Known) -> bool| {
        let mut fitting = known.iter().filter(|film| test(film));
        fitting.next().filter(|_| fitting.next().is_none()).map(|known| known.film.clone())
    };
    if known.iter().any(same) {
        return only(&same);
    }
    if let Some(found) = only(&longer) {
        return Some(found);
    }
    if !wanted_loose.is_empty() {
        let same_loose = |film: &Known| film.names.iter().any(|n| plain_loose(n) == wanted_loose);
        if known.iter().any(same_loose) {
            return only(&same_loose);
        }
    }
    // Disc labels sometimes carry only the subtitle ("The Force Awakens" for "Star Wars: The Force Awakens").
    if wanted.len() >= 6 {
        let sub_match = |film: &Known| {
            film.names.iter().any(|n| {
                subtitle(n).is_some_and(|sub| plain(sub) == wanted || (!wanted_loose.is_empty() && plain_loose(sub) == wanted_loose))
            })
        };
        if let Some(found) = only(&sub_match) {
            return Some(found);
        }
    }
    // Disc labels occasionally number the first film of a series ("SHREK 1" -> "Shrek").
    if base.len() >= 4 && wanted.strip_prefix(base) == Some("1") {
        let first = |film: &Known| film.names.iter().any(|n| plain(n) == base);
        if let Some(found) = only(&first) {
            return Some(found);
        }
    }
    // DVD labels often number sequels ("PIRATES_OF_THE_CARIBBEAN_2") when the real title has a
    // subtitle ("Pirates of the Caribbean: Dead Man's Chest"). If dropping trailing sequel digits
    // leaves a unique runtime-matching title starting with that series prefix, pick it.
    // The candidate must not be the first film itself, must not carry a different number ("Ocean's Twelve" for
    // "OCEANS_11"), and must come out after the first film when that is known.
    if base.len() >= 4 && base.len() < wanted.len() {
        let number: u32 = wanted[base.len()..].parse().unwrap_or(0);
        let later = |film: &Known| match (first_year.as_deref(), film.film.year()) {
            (Some(first), year) if !first.is_empty() && !year.is_empty() => year > first,
            _ => true,
        };
        let series = |film: &Known| {
            let names = || film.names.iter().filter(|n| !n.is_empty());
            names().any(|n| plain(n).starts_with(base))
                && names().all(|n| plain(n) != base)
                && names().all(|n| numbers(n).iter().all(|&found| found == number))
                && later(film)
        };
        return only(&series);
    }
    None
}

/// The numbers a title spells out, as digits, words or Roman numerals: "Ocean's Twelve" has 12, "Rocky II" has 2.
fn numbers(title: &str) -> Vec<u32> {
    const WORDS: [&str; 20] = [
        "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven", "twelve", "thirteen", "fourteen",
        "fifteen", "sixteen", "seventeen", "eighteen", "nineteen", "twenty",
    ];
    const ORDINALS: [&str; 10] = ["first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth", "tenth"];
    // "I", "V" and "X" are left out: they are words and names too ("Malcolm X").
    const ROMAN: [(&str, u32); 7] = [("ii", 2), ("iii", 3), ("iv", 4), ("vi", 6), ("vii", 7), ("viii", 8), ("ix", 9)];
    title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .filter_map(|word| {
            let word = word.to_lowercase();
            if word.chars().all(|c| c.is_ascii_digit()) {
                // Years and other long numbers ("2001: A Space Odyssey") are no sequel numbers.
                return (word.len() <= 2).then(|| word.parse().ok()).flatten();
            }
            let at = |list: &[&str]| list.iter().position(|w| *w == word).map(|i| i as u32 + 1);
            at(&WORDS).or_else(|| at(&ORDINALS)).or_else(|| ROMAN.iter().find(|(r, _)| *r == word).map(|(_, n)| *n))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doubt_is_left_to_the_user() {
        let film = |title: &str, tmdb| Known::from(Film { title: title.into(), tmdb, minutes: 100, ..Default::default() });
        let chosen = |films: &[Known], name: &str| choose(films.to_vec(), name, Duration::from_secs(6000)).map(|f| f.tmdb);
        assert_eq!(chosen(&[film("The Thing", 1), film("The Thing", 2)], "The Thing"), None, "two of one name");
        assert_eq!(chosen(&[film("The Thing", 1), film("The Thing Again", 2)], "The Thing"), Some(1));
        assert_eq!(chosen(&[film("Rise of the Cobra", 1)], "Rise of"), Some(1), "a label cut short");
        assert_eq!(chosen(&[film("Something Else", 1)], "The Thing"), None);
        assert_eq!(chosen(&[film("The Karate Kid", 1)], "KARATE KID, THE"), Some(1));
        assert_eq!(chosen(&[film("S.W.A.T.", 1)], "SWAT"), Some(1), "the A is no small word here");
        assert_eq!(chosen(&[film("The Thing", 1)], "The"), None, "nothing to go by");
        assert_eq!(
            chosen(&[film("Pirates of the Caribbean: Dead Man's Chest", 58)], "Pirates Of The Caribbean 2"),
            Some(58),
            "sequel number in DVD label matches unique runtime-fitting series entry"
        );
        let dated = |title: &str, tmdb, released: &str| {
            Known::from(Film { title: title.into(), tmdb, minutes: 100, released: released.into(), ..Default::default() })
        };
        assert_eq!(chosen(&[film("Shrek", 1)], "SHREK_2"), None, "the first film is no sequel");
        assert_eq!(chosen(&[film("Ocean's Twelve", 1)], "OCEANS_11"), None, "a different number");
        assert_eq!(chosen(&[film("Ocean's Eleven", 1)], "OCEANS_11"), Some(1), "the same number spelled out");
        assert_eq!(chosen(&[film("Rocky II", 1)], "ROCKY_2"), Some(1));
        assert_eq!(
            chosen(&[dated("Alien", 1, "1979-05-25"), dated("Alien Origins", 2, "1970-01-01")], "ALIEN_2"),
            None,
            "a sequel comes out after the first film"
        );
        assert_eq!(chosen(&[dated("Alien", 1, "1979-05-25"), dated("Aliens", 2, "1986-07-18")], "ALIEN_2"), Some(2));
        // Real-world disc labels: dropped possessives, Volume vs Vol., missing Chapter, subtitle-only, and numbered first film.
        assert_eq!(chosen(&[film("Assassin's Creed", 121856)], "Assassin Creed"), Some(121856));
        assert_eq!(chosen(&[film("A Dog's Purpose", 381289)], "A Dogs Purpose"), Some(381289));
        assert_eq!(chosen(&[film("Guardians of the Galaxy Vol. 3", 447365)], "Guardians of the Galaxy Volume 3"), Some(447365));
        assert_eq!(chosen(&[film("John Wick: Chapter 3 - Parabellum", 458156)], "John Wick 3 - Parabellum"), Some(458156));
        assert_eq!(chosen(&[film("Star Wars: The Force Awakens", 140607)], "The Force Awakens"), Some(140607));
        assert_eq!(chosen(&[film("Shrek", 808)], "Shrek 1"), Some(808));
    }

    #[test]
    fn lengths_of_every_cut_and_of_pal_fit() {
        let known = |minutes: &[u32]| Known { minutes: minutes.to_vec(), ..Default::default() };
        assert!(known(&[100]).fits(Duration::from_secs(96 * 60 - 200)), "PAL");
        assert!(known(&[137]).fits(Duration::from_secs(143 * 60)), "PAL runtime in DB fits NTSC disc");
        assert!(known(&[89, 94]).fits(Duration::from_secs(97 * 60)));
        assert!(!known(&[89]).fits(Duration::from_secs(97 * 60)));
        assert!(!known(&[0]).fits(Duration::from_secs(60)), "an unknown length");
    }

    #[test]
    fn auto_database_prefers_tmdb_and_falls_back_on_error() {
        let (tmdb, _) = tmdb::tests::server();
        let db = Database::Auto { tmdb, fallback: Wikidata::default() };
        assert!(db.tmdb().is_some());
        let (_, film) = db.identify("World: Part 2", "2018", Duration::from_secs(128 * 60)).unwrap();
        let film = film.unwrap();
        assert_eq!((film.tmdb, film.logo.as_deref(), film.backdrop.as_deref()), (77, Some("/l.png"), Some("/b.jpg")));
        assert_eq!(db.picture("/p.jpg").unwrap(), tmdb::tests::POSTER.as_bytes());

        // TMDB has one length only; Wikidata knows the longer cut, and the description still comes from TMDB.
        let (tmdb, _) = tmdb::tests::server();
        let cuts = Database::Auto { tmdb, fallback: wikidata::tests::stub_for_id(77, "World: Part 2", "128|150") };
        let (found, film) = cuts.identify("World Part 2", "", Duration::from_secs(150 * 60)).unwrap();
        assert_eq!((found.len(), film.unwrap().logo.as_deref()), (3, Some("/l.png")));

        // When TMDB rejects or fails, Auto falls back cleanly to Wikidata.
        let wd = wikidata::tests::stub_for_id(77, "Fallback Film", "128");
        let fallback_db = Database::Auto { tmdb: tmdb::tests::broken(), fallback: wd };
        assert_eq!(fallback_db.film(77).unwrap().title, "Fallback Film");
    }
}
