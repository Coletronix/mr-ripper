//! Free zero-login movie metadata: Wikidata (IDs, genres, directors, studios, countries, age
//! rating, release date, collection, trailers), Wikipedia REST API (plot summary and fallback
//! poster), and IMDb public suggestion CDN (official theatrical poster and top cast).
//!
//! No account, login, or API key is required.
use super::{Candidate, Film, Known, agent, choose};
use mrr_core::{Error, Result};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::time::Duration;

const SERVER: &str = "https://query.wikidata.org/sparql";
const WIKIPEDIA: &str = "https://en.wikipedia.org/api/rest_v1/page/summary";
pub(super) const WIKIPEDIA_SEARCH: &str = "https://en.wikipedia.org/w/api.php";
const IMDB_SUGGESTION: &str = "https://v3.sg.media-imdb.com/suggestion";
/// How long to wait when the server asks for it. Longer than that is the user's decision.
const PATIENCE: Duration = Duration::from_secs(20);

/// The films a search finds, best first. P4947 is the film's number at TMDB, and marks it as a film.
const SEARCH: &str = r#"SERVICE wikibase:mwapi {
    bd:serviceParam wikibase:endpoint "www.wikidata.org"; wikibase:api "Search"; wikibase:limit 15;
      mwapi:srsearch "WORDS haswbstatement:P4947"; mwapi:srlimit "15".
    ?film wikibase:apiOutputItem mwapi:title. ?rank wikibase:apiOrdinal true.
  }"#;

const FACTS: &str = r#"SELECT ?rank ?film (SAMPLE(?t) AS ?tmdb) (SAMPLE(?i) AS ?imdb) (SAMPLE(?l) AS ?label)
  (GROUP_CONCAT(DISTINCT ?a; separator="|") AS ?names) (GROUP_CONCAT(DISTINCT ?o; separator="|") AS ?originals)
  (GROUP_CONCAT(DISTINCT ?y; separator="|") AS ?years)
  (GROUP_CONCAT(DISTINCT ?m; separator="|") AS ?minutes)
WHERE {
  WHICH
  ?film wdt:P4947 ?t.
  OPTIONAL { ?film wdt:P345 ?i }
  OPTIONAL { ?film wdt:P577 ?date. FILTER(isLiteral(?date)) BIND(STR(YEAR(?date)) AS ?y) }
  OPTIONAL { ?film wdt:P2047 ?length. BIND(STR(?length) AS ?m) }
  OPTIONAL { ?film rdfs:label ?l. FILTER(LANG(?l) IN ("en", "mul")) }
  OPTIONAL { ?film skos:altLabel ?a. FILTER(LANG(?a) IN ("en", "mul")) }
  OPTIONAL { ?film wdt:P1476 ?original. BIND(STR(?original) AS ?o) }
}
GROUP BY ?rank ?film ORDER BY ?rank"#;

/// Zero-Cartesian-product UNION query that fetches rich metadata for a single film by TMDB id.
const DETAILS: &str = r#"SELECT ?kind ?val WHERE {
  ?film wdt:P4947 "TMDB_ID".
  { ?film rdfs:label ?val. FILTER(LANG(?val) IN ("en", "mul")) BIND("title" AS ?kind) }
  UNION { ?film wdt:P1476 ?val. BIND("orig" AS ?kind) }
  UNION { ?film wdt:P345 ?val. BIND("imdb" AS ?kind) }
  UNION { ?film wdt:P577 ?val. FILTER(isLiteral(?val)) BIND("date" AS ?kind) }
  UNION { ?film wdt:P2047 ?val. BIND("minutes" AS ?kind) }
  UNION { ?article schema:about ?film; schema:isPartOf <https://en.wikipedia.org/>. BIND(STR(?article) AS ?val) BIND("wiki" AS ?kind) }
  UNION { ?film wdt:P136 ?x. ?x rdfs:label ?val. FILTER(LANG(?val) = "en") BIND("genre" AS ?kind) }
  UNION { ?film wdt:P57 ?x. ?x rdfs:label ?val. FILTER(LANG(?val) = "en") BIND("director" AS ?kind) }
  UNION { ?film wdt:P272 ?x. ?x rdfs:label ?val. FILTER(LANG(?val) = "en") BIND("studio" AS ?kind) }
  UNION { ?film wdt:P495 ?x. ?x rdfs:label ?val. FILTER(LANG(?val) = "en") BIND("country" AS ?kind) }
  UNION { ?film wdt:P1657 ?x. ?x rdfs:label ?val. FILTER(LANG(?val) = "en") BIND("mpa" AS ?kind) }
  UNION { ?film wdt:P179 ?x. ?x rdfs:label ?val. FILTER(LANG(?val) = "en") BIND("series" AS ?kind) }
  UNION { ?film wdt:P1651 ?val. BIND("trailer" AS ?kind) }
}"#;

#[derive(Clone, Debug)]
pub struct Wikidata {
    server: String,
    wikipedia: Option<String>,
    wikipedia_search: Option<String>,
    imdb: Option<String>,
    enrich: bool,
}

#[derive(Deserialize)]
struct Answer<R> {
    results: Rows<R>,
}

#[derive(Deserialize)]
struct Rows<R> {
    bindings: Vec<R>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Row {
    tmdb: Value,
    imdb: Value,
    label: Value,
    names: Value,
    originals: Value,
    years: Value,
    minutes: Value,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct DetailRow {
    kind: Value,
    val: Value,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Value {
    value: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct WikiSummary {
    extract: String,
    originalimage: Option<WikiImage>,
    thumbnail: Option<WikiImage>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct WikiImage {
    source: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct WikiSearchResp {
    query: WikiSearchQuery,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct WikiSearchQuery {
    searchinfo: WikiSearchInfo,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct WikiSearchInfo {
    suggestion: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ImdbSuggestion {
    d: Vec<ImdbItem>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ImdbItem {
    id: String,
    s: String,
    i: Option<ImdbImage>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ImdbImage {
    #[serde(rename = "imageUrl")]
    image_url: String,
}

impl Value {
    fn list(&self) -> impl Iterator<Item = &str> {
        self.value.split('|').filter(|part| !part.is_empty())
    }
}

impl Row {
    fn known(self) -> Option<Known> {
        let mut names: Vec<String> = self.originals.list().chain(self.names.list()).map(str::to_owned).collect();
        if !self.label.value.is_empty() {
            names.insert(0, self.label.value);
        }
        let minutes: Vec<u32> = self.minutes.list().filter_map(|m| m.parse::<f64>().ok()).map(|m| m.round() as u32).collect();
        let film = Film {
            tmdb: self.tmdb.value.parse().ok()?,
            imdb: self.imdb.value,
            title: names.first()?.clone(),
            // The first showing anywhere, which is the year films are known by.
            released: self.years.list().min().unwrap_or("").to_owned(),
            minutes: minutes.first().copied().unwrap_or(0),
            ..Default::default()
        };
        Some(Known { film, names, minutes })
    }
}

/// Only words: signs mean something to the search, and quotes would end the text they are put into.
fn words(name: &str) -> String {
    let kept: String = name.chars().map(|c| if c.is_alphanumeric() || c == '\'' { c } else { ' ' }).collect();
    kept.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Clean Wikidata genre labels ("science fiction film" -> "Science Fiction").
fn clean_genre(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let stripped = lower
        .strip_suffix(" film")
        .or_else(|| lower.strip_suffix(" movie"))
        .unwrap_or(&lower)
        .trim();
    if stripped.is_empty() || matches!(stripped, "feature" | "live-action" | "sound" | "color" | "narrative") {
        return None;
    }
    let titled: String = stripped
        .split_whitespace()
        .map(|w| {
            let mut chars = w.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    Some(titled)
}

fn clean_collection(raw: &str) -> String {
    let trimmed = raw.trim();
    for suffix in [" (film series)", " film series", " series", " franchise"] {
        if let Some(base) = trimmed.strip_suffix(suffix)
            && !base.trim().is_empty()
        {
            return base.trim().to_owned();
        }
    }
    trimmed.to_owned()
}

fn iso_date(raw: &str) -> Option<String> {
    let date = raw.get(..10)?;
    let bytes = date.as_bytes();
    if bytes[4] == b'-' && bytes[7] == b'-' && bytes[0..4].iter().all(u8::is_ascii_digit) {
        Some(date.to_owned())
    } else {
        None
    }
}

impl Default for Wikidata {
    fn default() -> Self {
        // A development build can be pointed at a stand-in.
        let other = std::env::var("MRR_WIKIDATA_SERVER").ok().filter(|_| cfg!(debug_assertions));
        Self {
            server: other.unwrap_or_else(|| SERVER.to_owned()),
            wikipedia: Some(WIKIPEDIA.to_owned()),
            wikipedia_search: Some(WIKIPEDIA_SEARCH.to_owned()),
            imdb: Some(IMDB_SUGGESTION.to_owned()),
            enrich: true,
        }
    }
}

impl Wikidata {
    fn sparql<R: serde::de::DeserializeOwned>(&self, query: &str) -> Result<Vec<R>> {
        let failed = |error: ureq::Error| Error::other(format!("Wikidata did not answer: {error}"));
        let send = || agent().post(&self.server).header("Accept", "application/sparql-results+json").send_form([("query", query)]).map_err(failed);
        let mut response = send()?;
        if response.status().as_u16() == 429 {
            let wait = response.headers().get("retry-after").and_then(|v| v.to_str().ok()?.parse().ok()).map_or(Duration::from_secs(5), Duration::from_secs);
            if wait <= PATIENCE {
                std::thread::sleep(wait);
                response = send()?;
            }
        }
        match response.status().as_u16() {
            200 => {}
            429 | 503 => return Err(Error::other("Wikidata is busy; try again in a minute")),
            status => return Err(Error::other(format!("Wikidata answered with error {status}"))),
        }
        let text = response.body_mut().read_to_string().map_err(failed)?;
        let answer: Answer<R> = serde_json::from_str(&text).map_err(|e| Error::malformed(format!("Wikidata's answer: {e}")))?;
        Ok(answer.results.bindings)
    }

    fn ask(&self, which: &str) -> Result<Vec<Known>> {
        let rows: Vec<Row> = self.sparql(&FACTS.replace("WHICH", which))?;
        Ok(rows.into_iter().filter_map(Row::known).collect())
    }

    /// Best-effort zero-login enrichment: pulls full Jellyfin metadata from Wikidata, plot
    /// summary + fallback poster from Wikipedia REST API, and high-res poster + top billed cast
    /// from IMDb's public suggestion endpoint.
    pub fn enrich(&self, film: &mut Film) {
        if !self.enrich || film.tmdb == 0 {
            return;
        }
        let mut wiki_slug: Option<String> = None;
        if let Ok(rows) = self.sparql::<DetailRow>(&DETAILS.replace("TMDB_ID", &film.tmdb.to_string())) {
            let mut dates = Vec::new();
            let mut genres = BTreeSet::new();
            let mut directors = BTreeSet::new();
            let mut studios = BTreeSet::new();
            let mut countries = BTreeSet::new();
            let mut trailers = BTreeSet::new();
            let mut series = Vec::new();

            for row in rows {
                let val = row.val.value.trim();
                if val.is_empty() {
                    continue;
                }
                match row.kind.value.as_str() {
                    "title" if film.title.is_empty() => film.title = val.to_owned(),
                    "orig" if film.original_title.is_empty() => film.original_title = val.to_owned(),
                    "imdb" if film.imdb.is_empty() => film.imdb = val.to_owned(),
                    "date" => {
                        if let Some(d) = iso_date(val) {
                            dates.push(d);
                        }
                    }
                    "minutes" if film.minutes == 0 => {
                        if let Ok(m) = val.parse::<f64>() {
                            film.minutes = m.round().max(0.0) as u32;
                        }
                    }
                    "wiki" if wiki_slug.is_none() => {
                        if let Some(slug) = wiki_page(val) {
                            wiki_slug = Some(slug);
                        }
                    }
                    "genre" => {
                        if let Some(g) = clean_genre(val) {
                            genres.insert(g);
                        }
                    }
                    "director" => {
                        directors.insert(val.to_owned());
                    }
                    "studio" => {
                        studios.insert(val.to_owned());
                    }
                    "country" => {
                        countries.insert(val.to_owned());
                    }
                    "mpa" if film.age_rating.is_empty() => {
                        film.age_rating = val.to_owned();
                    }
                    "series" => {
                        series.push(clean_collection(val));
                    }
                    "trailer" => {
                        trailers.insert(val.to_owned());
                    }
                    _ => {}
                }
            }
            if let Some(earliest) = dates.into_iter().min() {
                film.released = earliest;
            }
            if film.original_title.is_empty() {
                film.original_title.clone_from(&film.title);
            }
            if film.genres.is_empty() {
                film.genres = genres.into_iter().take(6).collect();
            }
            if film.directors.is_empty() {
                film.directors = directors.into_iter().take(5).collect();
            }
            if film.studios.is_empty() {
                film.studios = studios.into_iter().take(5).collect();
            }
            if film.countries.is_empty() {
                film.countries = countries.into_iter().take(5).collect();
            }
            if film.trailers.is_empty() {
                film.trailers = trailers.into_iter().take(3).collect();
            }
            if film.collection.is_empty()
                && let Some(best) = series.into_iter().min_by_key(|s| s.len())
            {
                film.collection = best;
            }
        }

        // Official high-res theatrical poster and top billed cast via IMDb public suggestion CDN.
        if let Some(base) = &self.imdb
            && film.imdb.starts_with("tt")
            && film.imdb[2..].bytes().all(|b| b.is_ascii_digit())
            && let Some(item) = fetch_imdb_item(base, &film.imdb)
        {
            if let Some(img) = item.i
                && !img.image_url.is_empty()
            {
                film.poster = Some(img.image_url);
            }
            if film.actors.is_empty() && !item.s.is_empty() {
                film.actors = item
                    .s
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect();
            }
        }

        // Plot summary (and fallback poster if IMDb had none) via Wikipedia REST API.
        if let (Some(base), Some(slug)) = (&self.wikipedia, wiki_slug.as_deref())
            && let Some(summary) = fetch_wikipedia_summary(base, slug)
        {
            if film.plot.is_empty() && !summary.extract.trim().is_empty() {
                film.plot = summary.extract.trim().to_owned();
            }
            if film.poster.is_none() {
                let fallback = summary
                    .originalimage
                    .or(summary.thumbnail)
                    .map(|img| img.source)
                    .filter(|url| !url.is_empty());
                film.poster = fallback;
            }
        }
    }

    pub fn identify(&self, name: &str, year: &str, length: Duration) -> Result<(Vec<Candidate>, Option<Film>)> {
        let query_words = words(name);
        if query_words.is_empty() {
            return Ok((Vec::new(), None));
        }
        let mut known = self.ask(&SEARCH.replace("WORDS", &query_words))?;
        let mut match_name = name.to_owned();
        // Disc volume labels occasionally contain typos (e.g. "PIRATES_OF_THE_CARRIBEAN").
        // When Wikidata finds nothing, ask Wikipedia's typo-correcting search for a suggestion.
        if known.is_empty()
            && let Some(search_url) = &self.wikipedia_search
            && let Some(corrected) = fetch_wikipedia_suggestion(search_url, &query_words)
        {
            let corrected_words = words(&corrected);
            if !corrected_words.is_empty()
                && !corrected_words.eq_ignore_ascii_case(&query_words)
                && let Ok(found_retry) = self.ask(&SEARCH.replace("WORDS", &corrected_words))
                && !found_retry.is_empty()
            {
                known = found_retry;
                match_name = corrected;
            }
        }
        // The year as filled in decides between films of one name, unless it fits none.
        let year = year.trim();
        let of_year = |known: &Known| !year.is_empty() && known.film.year() == year;
        known.sort_by_key(|known| (!of_year(known), !known.fits(length)));
        let found = known.iter().map(|k| Candidate { tmdb: k.film.tmdb, title: k.film.title.clone(), year: k.film.year().to_owned() }).collect();
        if known.iter().any(of_year) {
            known.retain(of_year);
        }
        let mut chosen = choose(known, &match_name, length);
        if let Some(film) = chosen.as_mut() {
            self.enrich(film);
        }
        Ok((found, chosen))
    }

    pub fn film(&self, id: u64) -> Result<Film> {
        let known = self.ask(&format!("VALUES ?t {{ \"{id}\" }}"))?;
        let mut film = known.into_iter().next().map(|known| known.film).ok_or_else(|| Error::NotFound("this film on Wikidata".into()))?;
        self.enrich(&mut film);
        Ok(film)
    }
}

fn fetch_imdb_item(base: &str, imdb_id: &str) -> Option<ImdbItem> {
    let first = imdb_id.chars().next()?.to_ascii_lowercase();
    let url = format!("{base}/{first}/{imdb_id}.json");
    let mut resp = agent().get(&url).call().ok()?;
    if resp.status().as_u16() != 200 {
        return None;
    }
    let text = resp.body_mut().read_to_string().ok()?;
    let parsed: ImdbSuggestion = serde_json::from_str(&text).ok()?;
    parsed.d.into_iter().find(|item| item.id == imdb_id)
}

fn fetch_wikipedia_summary(base: &str, slug: &str) -> Option<WikiSummary> {
    let url = format!("{base}/{slug}");
    let mut resp = agent().get(&url).header("Accept", "application/json").call().ok()?;
    if resp.status().as_u16() != 200 {
        return None;
    }
    let text = resp.body_mut().read_to_string().ok()?;
    serde_json::from_str(&text).ok()
}

pub(super) fn fetch_wikipedia_suggestion(base: &str, query: &str) -> Option<String> {
    let srsearch = format!("{query} film");
    let mut resp = agent()
        .get(base)
        .query_pairs([
            ("action", "query"),
            ("list", "search"),
            ("format", "json"),
            ("srlimit", "1"),
            ("srinfo", "suggestion"),
            ("srsearch", srsearch.as_str()),
        ])
        .call()
        .ok()?;
    if resp.status().as_u16() != 200 {
        return None;
    }
    let text = resp.body_mut().read_to_string().ok()?;
    let parsed: WikiSearchResp = serde_json::from_str(&text).ok()?;
    let sug = parsed.query.searchinfo.suggestion.trim();
    if sug.is_empty() {
        return None;
    }
    let cleaned = sug.strip_suffix(" film").unwrap_or(sug).trim();
    (!cleaned.is_empty()).then(|| cleaned.to_owned())
}

/// The page part of a Wikipedia link, ready for the summary API. Sitelinks come percent-encoded except for `/`, which is
/// part of some titles ("Fahrenheit_9/11") and must be encoded so the API does not read it as a path.
fn wiki_page(url: &str) -> Option<String> {
    let (_, page) = url.split_once("/wiki/")?;
    let page = page.split(['?', '#']).next().unwrap_or("");
    (!page.is_empty()).then(|| page.replace('/', "%2F"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn wikipedia_pages_keep_their_slashes() {
        assert_eq!(wiki_page("https://en.wikipedia.org/wiki/Fahrenheit_9/11").as_deref(), Some("Fahrenheit_9%2F11"));
        assert_eq!(wiki_page("https://en.wikipedia.org/wiki/Am%C3%A9lie").as_deref(), Some("Am%C3%A9lie"));
        assert_eq!(wiki_page("https://en.wikipedia.org/wiki/"), None);
        assert_eq!(wiki_page("https://example.org/page"), None);
    }
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    const FOUND: &str = r#"{"head":{"vars":["rank"]},"results":{"bindings":[
      {"rank":{"type":"literal","value":"0"},"tmdb":{"type":"literal","value":"76"},"imdb":{"type":"literal","value":"tt0000076"},"label":{"type":"literal","value":"Island"},"names":{"type":"literal","value":"The Island|L'Île"},"years":{"type":"literal","value":"2017|2016"},"minutes":{"type":"literal","value":"107"}},
      {"tmdb":{"type":"literal","value":"77"},"label":{"type":"literal","value":"Island"},"names":{"type":"literal","value":""},"years":{"type":"literal","value":"2026"},"minutes":{"type":"literal","value":"115|108.0"}},
      {"tmdb":{"type":"literal","value":"78"},"originals":{"type":"literal","value":"Insel"},"years":{"type":"literal","value":""},"minutes":{"type":"literal","value":""}},
      {"tmdb":{"type":"literal","value":"not a number"},"label":{"type":"literal","value":"Island"}}]}}"#;

    /// A stand-in for Wikidata that gives these answers in turn. Returns it with what it was asked.
    fn server(answers: &'static [(&'static str, &'static str)]) -> (Wikidata, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = asked.clone();
        std::thread::spawn(move || {
            for ((status, body), stream) in answers.iter().zip(listener.incoming()) {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                    if line.trim().is_empty() {
                        break;
                    }
                }
                let mut form = vec![0; length];
                reader.read_exact(&mut form).unwrap();
                log.lock().unwrap().push(String::from_utf8(form).unwrap());
                write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        (Wikidata { server, wikipedia: None, wikipedia_search: None, imdb: None, enrich: false }, asked)
    }

    pub(crate) fn stub_for_id(tmdb: u64, title: &str, minutes: &str) -> Wikidata {
        let body = format!(
            r#"{{"head":{{"vars":["rank"]}},"results":{{"bindings":[{{"tmdb":{{"type":"literal","value":"{tmdb}"}},"label":{{"type":"literal","value":"{title}"}},"years":{{"type":"literal","value":"2018"}},"minutes":{{"type":"literal","value":"{minutes}"}}}}]}}}}"#
        );
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming().take(1) {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap_or(0);
                    }
                    if line.trim().is_empty() {
                        break;
                    }
                }
                if length > 0 {
                    let mut discard = vec![0; length];
                    let _ = reader.read_exact(&mut discard);
                }
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        Wikidata { server, wikipedia: None, wikipedia_search: None, imdb: None, enrich: false }
    }

    #[test]
    fn the_year_decides_between_films_of_one_name() {
        let (wikidata, asked) = server(&[("200 OK", FOUND), ("200 OK", FOUND), ("200 OK", FOUND)]);
        let length = Duration::from_secs(107 * 60);
        let (found, film) = wikidata.identify("THE_ISLAND\" } -x", "", length).unwrap();
        let found: Vec<_> = found.iter().map(|c| (c.tmdb, c.title.as_str(), c.year.as_str())).collect();
        assert_eq!(found, [(76, "Island", "2016"), (77, "Island", "2026"), (78, "Insel", "")]);
        assert_eq!(film, None);
        assert!(asked.lock().unwrap()[0].contains("THE+ISLAND+x+haswbstatement"), "{asked:?}");
        let (found, film) = wikidata.identify("The Island", "2026", length).unwrap();
        assert_eq!((found[0].tmdb, film.unwrap().tmdb), (77, 77));
        let film = wikidata.identify("The Island", "2016", length).unwrap().1.unwrap();
        assert_eq!((film.tmdb, film.imdb.as_str(), film.year()), (76, "tt0000076", "2016"));
    }

    #[test]
    fn waits_when_asked_to() {
        const BUSY: &str = "429 Too Many Requests\r\nRetry-After: 0";
        const LATER: &str = "429 Too Many Requests\r\nRetry-After: 900";
        let (wikidata, asked) = server(&[(BUSY, ""), ("200 OK", FOUND), (LATER, ""), ("200 OK", r#"{"results":{"bindings":[]}}"#)]);
        assert_eq!(wikidata.film(76).unwrap().title, "Island");
        assert_eq!(asked.lock().unwrap().len(), 2);
        assert!(wikidata.film(76).unwrap_err().to_string().contains("busy"));
        assert!(wikidata.film(76).unwrap_err().to_string().contains("Wikidata"));
        assert_eq!(wikidata.identify(" - ", "", Duration::ZERO).unwrap(), (Vec::new(), None), "nothing to ask for");
    }

    #[test]
    fn zero_login_enrichment_fetches_details_plot_and_poster() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let poster_url = format!("{base}/poster.jpg");
        let poster_for_thread = poster_url.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(4) {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                reader.read_line(&mut first).unwrap();
                let path = first.split(' ').nth(1).unwrap_or("").to_owned();
                let mut length = 0usize;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap_or(0);
                    }
                    if line.trim().is_empty() {
                        break;
                    }
                }
                if length > 0 {
                    let mut discard = vec![0; length];
                    let _ = reader.read_exact(&mut discard);
                }
                let body: Vec<u8> = match path.as_str() {
                    "/sparql" => r#"{"results":{"bindings":[
                        {"kind":{"value":"date"},"val":{"value":"2006-07-07T00:00:00Z"}},
                        {"kind":{"value":"genre"},"val":{"value":"adventure film"}},
                        {"kind":{"value":"director"},"val":{"value":"Gore Verbinski"}},
                        {"kind":{"value":"studio"},"val":{"value":"Walt Disney Pictures"}},
                        {"kind":{"value":"country"},"val":{"value":"United States"}},
                        {"kind":{"value":"mpa"},"val":{"value":"PG-13"}},
                        {"kind":{"value":"series"},"val":{"value":"Pirates of the Caribbean series"}},
                        {"kind":{"value":"trailer"},"val":{"value":"pJxYG8gZPbg"}},
                        {"kind":{"value":"wiki"},"val":{"value":"https://en.wikipedia.org/wiki/Dead_Mans_Chest"}}
                    ]}}"#
                    .as_bytes()
                    .to_vec(),
                    "/imdb/t/tt0383574.json" => format!(
                        r#"{{"d":[{{"id":"tt0383574","s":"Johnny Depp, Orlando Bloom","i":{{"imageUrl":"{poster_for_thread}"}}}}]}}"#
                    )
                    .into_bytes(),
                    "/wiki/Dead_Mans_Chest" => {
                        r#"{"extract":"Captain Jack Sparrow races to recover the heart of Davy Jones."}"#
                            .as_bytes()
                            .to_vec()
                    }
                    "/poster.jpg" => b"\xff\xd8\xff\xe0fake-jpeg-poster".to_vec(),
                    _ => b"{}".to_vec(),
                };
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
                stream.write_all(&body).unwrap();
            }
        });

        let wd = Wikidata {
            server: format!("{base}/sparql"),
            wikipedia: Some(format!("{base}/wiki")),
            wikipedia_search: None,
            imdb: Some(format!("{base}/imdb")),
            enrich: true,
        };
        let mut film = Film { tmdb: 58, imdb: "tt0383574".into(), title: "Pirates of the Caribbean: Dead Man's Chest".into(), minutes: 145, ..Default::default() };
        wd.enrich(&mut film);

        assert_eq!(film.released, "2006-07-07");
        assert_eq!(film.age_rating, "PG-13");
        assert_eq!(film.genres, ["Adventure"]);
        assert_eq!(film.directors, ["Gore Verbinski"]);
        assert_eq!(film.actors, ["Johnny Depp", "Orlando Bloom"]);
        assert_eq!(film.studios, ["Walt Disney Pictures"]);
        assert_eq!(film.countries, ["United States"]);
        assert_eq!(film.collection, "Pirates of the Caribbean");
        assert_eq!(film.trailers, ["pJxYG8gZPbg"]);
        assert!(film.plot.contains("Captain Jack Sparrow"));
        assert_eq!(film.poster.as_deref(), Some(poster_url.as_str()));

        let db = super::super::Database::Wikidata(wd);
        let dir = std::env::temp_dir().join(format!("mrr-wd-library-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (written, trouble) = crate::library::describe(&db, &film, &dir, &mrr_core::CancelToken::new()).unwrap();
        assert!(trouble.is_empty(), "{trouble:?}");
        assert!(written.iter().any(|p| p.ends_with("movie.nfo")));
        assert!(written.iter().any(|p| p.ends_with("folder.jpg")));
        let nfo = std::fs::read_to_string(dir.join("movie.nfo")).unwrap();
        assert!(nfo.contains("<director>Gore Verbinski</director>"));
        assert!(nfo.contains("<name>Johnny Depp</name>"));
        assert!(nfo.contains("<genre>Adventure</genre>"));
        assert!(nfo.contains("<uniqueid type=\"tmdb\" default=\"true\">58</uniqueid>"));
        assert!(nfo.contains("<uniqueid type=\"imdb\">tt0383574</uniqueid>"));
        assert_eq!(std::fs::read(dir.join("folder.jpg")).unwrap(), b"\xff\xd8\xff\xe0fake-jpeg-poster");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
