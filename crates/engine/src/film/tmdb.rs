//! The Movie Database (TMDB): everything about a film, and pictures. Uses a built-in key by default so metadata and
//! artwork work out of the box, or the user's own key when configured; only the searched title is sent.
use super::{Candidate, Film, Known, agent, choose, looks_like_image, plain};
use mrr_core::{Error, Result};
use serde::Deserialize;
use std::collections::HashSet;
use std::time::Duration;

/// Where a TMDB account shows its key.
pub const KEY_PAGE: &str = "https://www.themoviedb.org/settings/api";
pub const NOTICE: &str = "This product uses the TMDB API but is not endorsed or certified by TMDB.";
/// Built-in TMDB v3 key so metadata, posters, backdrops, and clearlogos work without manual setup.
pub const DEFAULT_KEY: &str = "8265bd1679663a7ea12ac168da84d2e8";

/// How many of the found films are compared by length.
const COMPARED: usize = 5;
const MAX_DIRECTORS: usize = 5;
const MAX_ACTORS: usize = 15;

/// Known disc/folder title aliases that TMDB search struggles to resolve verbatim.
const ALIASES: &[(&str, &str)] = &[
    ("kungfu panda", "Kung Fu Panda"),
    ("the bad guys", "The Bad Guys"),
    ("the nightmare before christmas", "The Nightmare Before Christmas"),
    ("the polar express", "The Polar Express"),
    ("polar express 3d", "The Polar Express"),
    ("laracroft", "Tomb Raider"),
    ("tron legacy", "Tron Legacy"),
    ("star wars phantom menance", "Star Wars: Episode I - The Phantom Menace"),
    ("star wars i phantom menance", "Star Wars: Episode I - The Phantom Menace"),
    ("star trek into darkness", "Star Trek Into Darkness"),
    ("star wars the clone wars", "Star Wars: The Clone Wars"),
    ("resident evil - the final chapter", "Resident Evil - The Final Chapter"),
];

/// Trailing edition/format suffixes common on DVD/Blu-ray labels that are not part of TMDB titles.
const EDITION_SUFFIXES: &[&str] = &[
    "unrated edition",
    "unrated cut",
    "unrated",
    "extended edition",
    "extended cut",
    "extended",
    "director's cut",
    "directors cut",
    "special edition",
    "collector's edition",
    "collectors edition",
    "theatrical cut",
    "theatrical",
    "ultimate edition",
    "anniversary edition",
    "remastered",
    "widescreen",
    "fullscreen",
    "3d",
];

/// Possessive studio/banner prefixes sometimes printed on disc labels ("Marvel's The Avengers").
const STUDIO_PREFIXES: &[&str] = &[
    "disney pixar's ",
    "marvel's ",
    "disney's ",
    "pixar's ",
    "dreamworks' ",
    "dreamworks's ",
];

#[derive(Clone, Debug)]
pub struct Tmdb {
    key: String,
    api: String,
    pictures: String,
    spelling: Option<String>,
}

#[derive(Deserialize)]
struct Page {
    #[serde(default)]
    results: Vec<RawFilm>,
}

#[derive(Deserialize)]
struct Named {
    name: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawFilm {
    id: u64,
    title: String,
    original_title: String,
    overview: Option<String>,
    tagline: Option<String>,
    release_date: Option<String>,
    imdb_id: Option<String>,
    runtime: Option<u32>,
    vote_average: f32,
    poster_path: Option<String>,
    backdrop_path: Option<String>,
    belongs_to_collection: Option<Named>,
    genres: Vec<Named>,
    production_companies: Vec<Named>,
    production_countries: Vec<Named>,
    keywords: Keywords,
    release_dates: Releases,
    videos: Videos,
    images: Images,
    credits: Credits,
    alternative_titles: AlternativeTitles,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Credits {
    cast: Vec<Named>,
    crew: Vec<CrewMember>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct CrewMember {
    name: String,
    job: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct AlternativeTitles {
    titles: Vec<AltTitle>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct AltTitle {
    title: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Keywords {
    keywords: Vec<Named>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Releases {
    results: Vec<Country>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct Country {
    iso_3166_1: String,
    release_dates: Vec<Release>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct Release {
    certification: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Videos {
    results: Vec<Video>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct Video {
    site: String,
    key: String,
    r#type: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Images {
    logos: Vec<Picture>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct Picture {
    file_path: String,
    iso_639_1: Option<String>,
}

fn names(list: Vec<Named>) -> Vec<String> {
    list.into_iter().map(|n| n.name).collect()
}

fn unique_names(iter: impl IntoIterator<Item = String>, limit: usize) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for name in iter {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            continue;
        }
        if seen.insert(trimmed.to_lowercase()) {
            out.push(trimmed.to_owned());
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

impl RawFilm {
    fn candidate(&self) -> Candidate {
        Candidate { tmdb: self.id, title: self.title.clone(), year: self.release_date.as_deref().and_then(|d| d.get(..4)).unwrap_or("").to_owned() }
    }
    fn into_known(self) -> Known {
        let american = self.release_dates.results.into_iter().find(|c| c.iso_3166_1 == "US");
        // Players show PNG; some logos are only there as drawings.
        let logo = |language: Option<&str>| self.images.logos.iter().find(|p| p.iso_639_1.as_deref() == language && p.file_path.ends_with(".png"));
        let logo = logo(Some("en")).or_else(|| logo(None)).map(|p| p.file_path.clone());
        let original_title = if self.original_title.trim().is_empty() { self.title.clone() } else { self.original_title };
        let directors = unique_names(
            self.credits.crew.into_iter().filter(|c| c.job.eq_ignore_ascii_case("Director")).map(|c| c.name),
            MAX_DIRECTORS,
        );
        let actors = unique_names(self.credits.cast.into_iter().map(|c| c.name), MAX_ACTORS);
        let mut alt_names = vec![self.title.clone(), original_title.clone()];
        for alt in self.alternative_titles.titles {
            let trimmed = alt.title.trim();
            if !trimmed.is_empty() && !alt_names.iter().any(|n| n.eq_ignore_ascii_case(trimmed)) {
                alt_names.push(trimmed.to_owned());
            }
        }
        let runtime = self.runtime.unwrap_or(0);
        let film = Film {
            tmdb: self.id,
            imdb: self.imdb_id.unwrap_or_default(),
            title: self.title,
            original_title,
            plot: self.overview.unwrap_or_default().trim().to_owned(),
            tagline: self.tagline.unwrap_or_default().trim().to_owned(),
            released: self.release_date.unwrap_or_default(),
            minutes: runtime,
            rating: self.vote_average,
            age_rating: american.and_then(|c| c.release_dates.into_iter().map(|r| r.certification).find(|c| !c.is_empty())).unwrap_or_default(),
            collection: self.belongs_to_collection.map(|c| c.name).unwrap_or_default(),
            genres: names(self.genres),
            directors,
            actors,
            studios: names(self.production_companies),
            countries: names(self.production_countries),
            tags: self.keywords.keywords.into_iter().map(|k| k.name.trim().to_lowercase()).filter(|k| !k.is_empty()).collect(),
            trailers: self
                .videos
                .results
                .into_iter()
                .filter(|v| v.site == "YouTube" && matches!(v.r#type.as_str(), "Trailer" | "Teaser") && !v.key.is_empty())
                .map(|v| v.key)
                .collect(),
            poster: self.poster_path,
            backdrop: self.backdrop_path,
            logo,
        };
        Known { film, names: alt_names, minutes: vec![runtime] }
    }
}

/// Strip rip/disc suffixes, split an embedded `(YYYY)` if present, normalise spacing around dashes,
/// and apply known title aliases before querying TMDB.
pub(crate) fn clean_search_name(raw: &str) -> (String, String) {
    let mut name = raw.trim().to_owned();
    for ext in [".mkv", ".mp4", ".avi", ".m4v", ".mov"] {
        if let Some(stem) = without_ending(&name, ext) {
            name = stem.trim().to_owned();
            break;
        }
    }
    loop {
        let before = name.clone();
        name = strip_rip_suffix(&name);
        if name == before {
            break;
        }
    }
    let (mut cleaned, year) = crate::backups::split_year(&name);
    cleaned = normalise_spacing(&cleaned);
    let key = cleaned.to_lowercase();
    if let Some((_, alias)) = ALIASES.iter().find(|(k, _)| *k == key) {
        cleaned = (*alias).to_owned();
    }
    (cleaned, year)
}

/// The text before an ASCII ending in any case, unless nothing is left. Names may hold letters of several bytes.
fn without_ending<'a>(name: &'a str, ending: &str) -> Option<&'a str> {
    let (stem, tail) = name.split_at_checked(name.len().checked_sub(ending.len())?)?;
    (!stem.is_empty() && tail.eq_ignore_ascii_case(ending)).then_some(stem)
}

fn strip_rip_suffix(name: &str) -> String {
    let trimmed = name.trim();
    // Trailing `_t00`, `_t01`, ... from MakeMKV file stems.
    if let Some(pos) = trimmed.rfind('_') {
        let tail = &trimmed[pos + 1..];
        if (tail.starts_with('t') || tail.starts_with('T')) && tail.len() > 1 && tail[1..].bytes().all(|b| b.is_ascii_digit()) {
            return trimmed[..pos].trim().to_owned();
        }
    }
    // Trailing `-FPL_MainFeature` or `-(NB1|B1|C1|D1|E1|A1)`.
    for pat in ["-fpl_mainfeature", " fpl_mainfeature", "-nb1", "-a1", "-b1", "-c1", "-d1", "-e1"] {
        if let Some(stem) = without_ending(trimmed, pat) {
            return stem.trim().to_owned();
        }
    }
    // Trailing `[ -]BLU-RAY`, `[ -]BLURAY`, `[ -]DVD`, `[ -]4K`.
    for pat in [" - blu-ray", " - bluray", " - dvd", " - 4k", "-blu-ray", "-bluray", "-dvd", " blu-ray", " bluray"] {
        if let Some(stem) = without_ending(trimmed, pat) {
            return stem.trim().to_owned();
        }
    }
    // Trailing `[ -]DISC[ -]<digits>` or `[ -]DISK[ -]<digits>`.
    // ASCII only: other letters can change their length, and the positions are used in the original.
    let lower = trimmed.to_ascii_lowercase();
    for marker in [" disc ", " disk ", "-disc-", "-disk-", " disc-", " disk-", "-disc ", "-disk "] {
        if let Some(pos) = lower.rfind(marker) {
            let digits = trimmed[pos + marker.len()..].trim();
            if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                return trimmed[..pos].trim().to_owned();
            }
        }
    }
    trimmed.to_owned()
}

fn normalise_spacing(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len() + 4);
    for (i, &c) in chars.iter().enumerate() {
        if c == '-' {
            let prev_non_ws = i > 0 && !chars[i - 1].is_whitespace();
            let next_ws = chars.get(i + 1).is_some_and(|n| n.is_whitespace());
            let prev_ws = i > 0 && chars[i - 1].is_whitespace();
            let next_non_ws = chars.get(i + 1).is_some_and(|n| !n.is_whitespace());
            if prev_non_ws && next_ws {
                out.push_str(" -");
                continue;
            }
            if prev_ws && next_non_ws {
                out.push_str("- ");
                continue;
            }
        }
        out.push(c);
    }
    let collapsed = out.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.strip_suffix(" -").unwrap_or(&collapsed).trim().to_owned()
}

fn strip_edition_suffixes(name: &str) -> String {
    let mut cur = name.trim().to_owned();
    loop {
        let mut stripped = None;
        for suffix in EDITION_SUFFIXES {
            for sep in [" - ", " "] {
                let tail = format!("{sep}{suffix}");
                if let Some(stem) = without_ending(&cur, &tail) {
                    let candidate = stem.trim().to_owned();
                    if !candidate.is_empty() {
                        stripped = Some(candidate);
                        break;
                    }
                }
            }
            if stripped.is_some() {
                break;
            }
        }
        match stripped {
            Some(next) => cur = next,
            None => return cur,
        }
    }
}

fn fallback_queries(cleaned: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |candidate: String| {
        let candidate = candidate.trim().to_owned();
        if !candidate.is_empty()
            && !candidate.eq_ignore_ascii_case(cleaned)
            && !out.iter().any(|existing: &String| existing.eq_ignore_ascii_case(&candidate))
        {
            out.push(candidate);
        }
    };
    let no_edition = strip_edition_suffixes(cleaned);
    push(no_edition.clone());
    // "Shrek 1" -> "Shrek" when a disc numbers the first film of a series.
    let base_for_one = if no_edition.is_empty() { cleaned } else { no_edition.as_str() };
    if let Some(stem) = base_for_one.strip_suffix(" 1")
        && stem.trim().len() >= 4
    {
        push(stem.trim().to_owned());
    }
    // Possessive studio prefixes on disc labels ("Marvel's The Avengers" -> "The Avengers").
    let lower = cleaned.to_ascii_lowercase();
    for prefix in STUDIO_PREFIXES {
        if lower.starts_with(prefix) && cleaned.len() > prefix.len() {
            push(cleaned[prefix.len()..].to_owned());
        }
    }
    // Replace embedded hyphens with spaces as a last cleanup ("Surf's Up 2 - Wave Mania" -> "Surf's Up 2 Wave Mania").
    if cleaned.contains('-') {
        let dehyphenated = cleaned.replace('-', " ").split_whitespace().collect::<Vec<_>>().join(" ");
        push(dehyphenated);
    }
    out
}

impl Default for Tmdb {
    fn default() -> Self {
        Self::new(DEFAULT_KEY).expect("built-in TMDB key is non-empty")
    }
}

impl Tmdb {
    /// `None` without a key.
    pub fn new(key: &str) -> Option<Self> {
        let key = key.trim();
        let (mut api, mut pictures) = ("https://api.themoviedb.org/3".to_owned(), "https://image.tmdb.org/t/p/original".to_owned());
        let mut spelling = Some(super::wikidata::WIKIPEDIA_SEARCH.to_owned());
        // A development build can be pointed at a stand-in.
        if cfg!(debug_assertions)
            && let Ok(server) = std::env::var("MRR_TMDB_SERVER")
        {
            (api, pictures, spelling) = (server.clone(), format!("{server}/t"), None);
        }
        (!key.is_empty()).then(|| Self { key: key.to_owned(), api, pictures, spelling })
    }

    fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<String> {
        let mut request = agent().get(format!("{}{path}", self.api)).query_pairs(query.iter().copied());
        // An account shows a short key and a long token; either will do.
        request = if self.key.len() > 40 { request.header("Authorization", format!("Bearer {}", self.key)) } else { request.query("api_key", &self.key) };
        // An error's text may quote the address, and with it the key.
        let failed = |error: ureq::Error| Error::other(format!("TMDB did not answer: {error}").replace(&self.key, "…"));
        let mut response = request.call().map_err(failed)?;
        match response.status().as_u16() {
            200 => response.body_mut().read_to_string().map_err(failed),
            401 => Err(Error::other("TMDB does not accept this key")),
            404 => Err(Error::NotFound("this film on TMDB".into())),
            429 => Err(Error::other("TMDB is busy; try again in a moment")),
            status => Err(Error::other(format!("TMDB answered with error {status}"))),
        }
    }

    fn parse<T: serde::de::DeserializeOwned>(text: &str) -> Result<T> {
        serde_json::from_str(text).map_err(|e| Error::malformed(format!("TMDB's answer: {e}")))
    }

    /// Fails when the key is not accepted.
    pub fn check(&self) -> Result<()> {
        self.get("/configuration", &[]).map(|_| ())
    }

    pub fn search(&self, name: &str, year: &str) -> Result<Vec<Candidate>> {
        let mut query = vec![("query", name.trim())];
        if !year.trim().is_empty() {
            query.push(("year", year.trim()));
        }
        let page: Page = Self::parse(&self.get("/search/movie", &query)?)?;
        Ok(page.results.iter().map(RawFilm::candidate).collect())
    }

    pub fn film(&self, id: u64) -> Result<Film> {
        self.film_known(id).map(|known| known.film)
    }

    fn film_known(&self, id: u64) -> Result<Known> {
        let query = [
            ("append_to_response", "keywords,release_dates,videos,images,credits,alternative_titles"),
            ("include_image_language", "en,null"),
        ];
        let film = Self::parse::<RawFilm>(&self.get(&format!("/movie/{id}"), &query)?)?;
        // Some answers are well-formed and say nothing; a film must not lose its name to one.
        if film.id != id || film.title.trim().is_empty() {
            return Err(Error::malformed("TMDB's answer is not about this film"));
        }
        Ok(film.into_known())
    }

    fn try_identify(&self, query: &str, match_name: &str, year: &str, length: Duration) -> Result<(Vec<Candidate>, Option<Film>)> {
        let mut found = self.search(query, year)?;
        if found.is_empty() && !year.is_empty() {
            found = self.search(query, "")?;
        }
        if found.is_empty() {
            return Ok((found, None));
        }
        // Inspect year-matching and closest-titled candidates first so our detail budget covers the best hits.
        let wanted = plain(match_name);
        let mut order: Vec<usize> = (0..found.len()).collect();
        order.sort_by_key(|&i| {
            let c = &found[i];
            let of_year = !year.is_empty() && c.year == year;
            let same_title = !wanted.is_empty() && plain(&c.title) == wanted;
            (!of_year, !same_title)
        });
        let mut known = Vec::new();
        for &idx in order.iter().take(COMPARED) {
            known.push(self.film_known(found[idx].tmdb)?);
        }
        let fits_by_id = |id: u64| known.iter().find(|k| k.film.tmdb == id).is_some_and(|k| k.fits(length));
        let of_year = |y: &str| !year.is_empty() && y == year;
        found.sort_by_key(|c| (!of_year(&c.year), !fits_by_id(c.tmdb)));
        if known.iter().any(|k| of_year(k.film.year())) {
            known.retain(|k| of_year(k.film.year()));
        }
        Ok((found, choose(known, match_name, length)))
    }

    pub fn identify(&self, name: &str, year: &str, length: Duration) -> Result<(Vec<Candidate>, Option<Film>)> {
        let (cleaned, embedded_year) = clean_search_name(name);
        if cleaned.is_empty() {
            return Ok((Vec::new(), None));
        }
        let eff_year = if year.trim().is_empty() { embedded_year.as_str() } else { year.trim() };
        let (mut best_found, film) = self.try_identify(&cleaned, &cleaned, eff_year, length)?;
        if film.is_some() {
            return Ok((best_found, film));
        }
        for alt in fallback_queries(&cleaned) {
            let (found, film) = match self.try_identify(&alt, &alt, eff_year, length) {
                Ok(answer) => answer,
                // What was found before is still worth showing.
                Err(_) if !best_found.is_empty() => break,
                Err(error) => return Err(error),
            };
            if film.is_some() {
                return Ok((found, film));
            }
            if best_found.is_empty() && !found.is_empty() {
                best_found = found;
            }
        }
        // Disc volume labels occasionally contain typos ("PIRATES_OF_THE_CARRIBEAN"). When TMDB finds nothing,
        // ask Wikipedia's spelling-suggestion API and retry TMDB with the corrected title.
        if best_found.is_empty()
            && let Some(spell_url) = &self.spelling
            && let Some(corrected) = super::wikidata::fetch_wikipedia_suggestion(spell_url, &cleaned)
            && !corrected.eq_ignore_ascii_case(&cleaned)
            && let Ok((found, film)) = self.try_identify(&corrected, &corrected, eff_year, length)
            && (!found.is_empty() || film.is_some())
        {
            return Ok((found, film));
        }
        Ok((best_found, None))
    }

    /// A picture in the size it was uploaded in.
    pub fn picture(&self, path: &str) -> Result<Vec<u8>> {
        let failed = |error: ureq::Error| Error::other(format!("TMDB's picture did not arrive: {error}"));
        let mut response = agent().get(format!("{}{path}", self.pictures)).call().map_err(failed)?;
        if response.status().as_u16() != 200 {
            return Err(Error::other(format!("TMDB's picture server answered with error {}", response.status().as_u16())));
        }
        let data = response.body_mut().with_config().limit(60 << 20).read_to_vec().map_err(failed)?;
        // A hotel's login page also comes with status 200, and a poster that is there is never fetched again.
        if looks_like_image(&data) { Ok(data) } else { Err(Error::malformed("TMDB's picture is not one")) }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    const DETAILS: &str = r#"{"id":77,"imdb_id":"tt0000077","title":"World: Part 2","original_title":"World: Part 2","overview":"Dinosaurs & <people>.",
      "tagline":"Again.","release_date":"2018-06-06","runtime":128,"vote_average":6.5,"poster_path":"/p.jpg","backdrop_path":"/b.jpg",
      "belongs_to_collection":{"id":1,"name":"World Collection"},"genres":[{"id":1,"name":"Action"}],
      "production_companies":[{"name":"Big Studio"}],"production_countries":[{"iso_3166_1":"US","name":"United States of America"}],
      "keywords":{"keywords":[{"id":1,"name":"Island"}]},
      "release_dates":{"results":[{"iso_3166_1":"DE","release_dates":[{"certification":"12"}]},{"iso_3166_1":"US","release_dates":[{"certification":""},{"certification":"PG-13"}]}]},
      "videos":{"results":[{"site":"YouTube","key":"abc","type":"Trailer"},{"site":"YouTube","key":"def","type":"Clip"}]},
      "credits":{"crew":[{"name":"Jane Director","job":"Director"},{"name":"Someone Else","job":"Producer"}],"cast":[{"name":"Lead Actor"},{"name":"Co Star"}]},
      "alternative_titles":{"titles":[{"title":"World Part Two"}]},
      "images":{"logos":[{"file_path":"/l.svg","iso_639_1":"en"},{"file_path":"/l.png","iso_639_1":"en"}]}}"#;
    pub(crate) const POSTER: &str = "RIFF\0\0\0\0WEBPposter";
    pub(crate) const BACKDROP: &str = "RIFF\0\0\0\0WEBPbackdrop";
    const SEARCH: &str = r#"{"page":1,"results":[{"id":76,"title":"World","release_date":"2015-06-06"},{"id":77,"title":"World: Part 2","release_date":"2018-06-06"},{"id":78,"title":"World: Part 2 Uncut","release_date":""}]}"#;

    /// A stand-in for TMDB. Returns it with the addresses it was asked for.
    pub(crate) fn server() -> (Tmdb, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = asked.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                let path = lines.next().unwrap().unwrap().split(' ').nth(1).unwrap().to_owned();
                while lines.next().is_some_and(|line| !line.unwrap().is_empty()) {}
                let (status, body) = match path.split('?').next().unwrap() {
                    _ if !path.starts_with("/t/") && !path.contains("api_key=right") => ("401 Unauthorized", "{}".to_owned()),
                    // A retry without the edition that gets no answer.
                    "/search/movie" if path.contains("Offline") && !path.contains("Unrated") => ("500 Internal Server Error", "{}".to_owned()),
                    "/search/movie" => ("200 OK", SEARCH.to_owned()),
                    "/movie/77" => ("200 OK", DETAILS.to_owned()),
                    "/movie/76" => ("200 OK", r#"{"id":76,"title":"World","runtime":124,"release_date":"2015-06-06"}"#.to_owned()),
                    "/movie/78" => ("200 OK", r#"{"id":78,"title":"World: Part 2 Uncut","runtime":null}"#.to_owned()),
                    "/configuration" => ("200 OK", "{}".to_owned()),
                    "/t/b.jpg" => ("200 OK", BACKDROP.to_owned()),
                    "/t/p.jpg" => ("200 OK", POSTER.to_owned()),
                    "/movie/80" => ("200 OK", "{}".to_owned()),
                    "/t/login.jpg" => ("200 OK", "<html>Welcome to the hotel</html>".to_owned()),
                    _ => ("404 Not Found", "{}".to_owned()),
                };
                log.lock().unwrap().push(path);
                write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        (Tmdb { key: "right".into(), pictures: format!("{address}/t"), api: address, spelling: None }, asked)
    }

    pub(crate) fn broken() -> Tmdb {
        let (mut tmdb, _) = server();
        tmdb.key = "wrong".into();
        tmdb
    }

    #[test]
    fn finds_the_film_by_name_and_length() {
        let (tmdb, asked) = server();
        let (found, film) = tmdb.identify("WORLD PART 2", "2018", Duration::from_secs(128 * 60 + 10)).unwrap();
        assert_eq!(found.len(), 3);
        assert_eq!(found[2].year, "");
        let film = film.unwrap();
        assert_eq!((film.tmdb, film.year(), film.age_rating.as_str(), film.logo.as_deref()), (77, "2018", "PG-13", Some("/l.png")));
        assert_eq!((film.trailers.as_slice(), film.collection.as_str()), (["abc".to_owned()].as_slice(), "World Collection"));
        assert_eq!(film.directors, ["Jane Director"]);
        assert_eq!(film.actors, ["Lead Actor", "Co Star"]);
        assert_eq!(film.tags, ["island"]);
        assert!(asked.lock().unwrap()[0].contains("query=WORLD%20PART%202"), "{asked:?}");
        let (_, wrong_length) = tmdb.identify("World Part 2", "", Duration::from_secs(45 * 60)).unwrap();
        assert_eq!(wrong_length, None);
    }

    #[test]
    fn cleans_rip_suffixes_aliases_and_edition_fallbacks() {
        assert_eq!(clean_search_name("Kungfu Panda"), ("Kung Fu Panda".into(), "".into()));
        assert_eq!(clean_search_name("laracroft"), ("Tomb Raider".into(), "".into()));
        assert_eq!(clean_search_name("Polar Express 3D"), ("The Polar Express".into(), "".into()));
        assert_eq!(
            clean_search_name("Star Wars Phantom Menance"),
            ("Star Wars: Episode I - The Phantom Menace".into(), "".into())
        );
        assert_eq!(
            clean_search_name("The Hunger Games- Catching Fire (2013) - Bluray"),
            ("The Hunger Games - Catching Fire".into(), "2013".into())
        );
        assert_eq!(
            clean_search_name("Surf's Up 2- Wave Mania"),
            ("Surf's Up 2 - Wave Mania".into(), "".into())
        );
        assert_eq!(clean_search_name("Avatar_t00.mkv"), ("Avatar".into(), "".into()));
        assert_eq!(clean_search_name("Avatar-FPL_MainFeature"), ("Avatar".into(), "".into()));
        assert_eq!(clean_search_name("Avatar DISC 1"), ("Avatar".into(), "".into()));
        assert_eq!(fallback_queries("Hitman Unrated"), ["Hitman"]);
        assert_eq!(fallback_queries("SHREK 1 3D"), ["SHREK 1", "SHREK"]);
        assert_eq!(fallback_queries("Marvel's The Avengers"), ["The Avengers"]);
    }

    #[test]
    fn titles_in_any_script_are_cleaned() {
        for name in ["Amélie", "Léon", "Pokémon", "Les Misérables", "千と千尋の神隠し", "é", "İİİİ"] {
            assert_eq!(clean_search_name(name), (name.into(), "".into()));
            assert_eq!(clean_search_name(&format!("{name} DISC 1")).0, name);
            assert_eq!(clean_search_name(&format!("{name}_t00.MKV")).0, name);
            assert_eq!(clean_search_name(&format!("{name} - Bluray")).0, name);
            assert!(fallback_queries(name).is_empty());
            assert_eq!(fallback_queries(&format!("{name} Unrated")), [name]);
        }
        assert_eq!(fallback_queries("Disney's Æon İ"), ["Æon İ"]);
    }

    #[test]
    fn a_failed_retry_keeps_what_was_found() {
        let (tmdb, _) = server();
        let (found, film) = tmdb.identify("World: Part 2 Offline Unrated", "", Duration::from_secs(45 * 60)).unwrap();
        assert_eq!((found.len(), film), (3, None));
    }

    #[test]
    fn matches_alternative_titles_and_edition_stripped_fallbacks() {
        let (tmdb, _) = server();
        let (_, alt) = tmdb.identify("World Part Two", "2018", Duration::from_secs(128 * 60)).unwrap();
        assert_eq!(alt.unwrap().tmdb, 77, "matches TMDB alternative title");
        let (_, edition) = tmdb.identify("World: Part 2 Unrated", "2018", Duration::from_secs(128 * 60)).unwrap();
        assert_eq!(edition.unwrap().tmdb, 77, "strips Unrated suffix to match");
    }

    #[test]
    fn answers_that_say_nothing_are_no_answers() {
        let (tmdb, _) = server();
        assert!(tmdb.film(80).is_err());
        assert!(tmdb.picture("/login.jpg").is_err());
        for text in ["", "null", "[]", "<html>", r#"{"results":null}"#] {
            assert!(Tmdb::parse::<Page>(text).is_err() || text == "[]", "{text}");
        }
    }

    #[test]
    fn a_wrong_key_is_said_and_never_shown() {
        let (mut tmdb, _) = server();
        assert!(tmdb.check().is_ok());
        tmdb.key = "secretkey".into();
        assert_eq!(tmdb.check().unwrap_err().to_string(), "TMDB does not accept this key");
        tmdb.api = "http://127.0.0.1:1".into();
        assert!(!tmdb.check().unwrap_err().to_string().contains("secretkey"));
        assert!(Tmdb::new("  ").is_none());
        assert_eq!(Tmdb::default().key, DEFAULT_KEY);
    }
}
