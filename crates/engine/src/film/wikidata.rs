//! Wikidata: free facts about films, for everybody and without a key. It has names, years, lengths and the numbers other
//! databases know a film by, but no descriptions or posters. Only the words that are searched for are sent.
use super::{Candidate, Film, Known, agent, choose};
use mrr_core::{Error, Result};
use serde::Deserialize;
use std::time::Duration;

const SERVER: &str = "https://query.wikidata.org/sparql";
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

#[derive(Clone, Debug)]
pub struct Wikidata {
    server: String,
}

#[derive(Deserialize)]
struct Answer {
    results: Rows,
}

#[derive(Deserialize)]
struct Rows {
    bindings: Vec<Row>,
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
struct Value {
    value: String,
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

impl Default for Wikidata {
    fn default() -> Self {
        // A development build can be pointed at a stand-in.
        let other = std::env::var("MRR_WIKIDATA_SERVER").ok().filter(|_| cfg!(debug_assertions));
        Self { server: other.unwrap_or_else(|| SERVER.to_owned()) }
    }
}

impl Wikidata {
    fn ask(&self, which: &str) -> Result<Vec<Known>> {
        let failed = |error: ureq::Error| Error::other(format!("Wikidata did not answer: {error}"));
        let query = FACTS.replace("WHICH", which);
        let send = || agent().post(&self.server).header("Accept", "application/sparql-results+json").send_form([("query", query.as_str())]).map_err(failed);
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
        let answer: Answer = serde_json::from_str(&text).map_err(|e| Error::malformed(format!("Wikidata's answer: {e}")))?;
        Ok(answer.results.bindings.into_iter().filter_map(Row::known).collect())
    }

    pub fn identify(&self, name: &str, year: &str, length: Duration) -> Result<(Vec<Candidate>, Option<Film>)> {
        let words = words(name);
        if words.is_empty() {
            return Ok((Vec::new(), None));
        }
        let mut known = self.ask(&SEARCH.replace("WORDS", &words))?;
        // The year as filled in decides between films of one name, unless it fits none.
        let year = year.trim();
        let of_year = |known: &Known| !year.is_empty() && known.film.year() == year;
        known.sort_by_key(|known| (!of_year(known), !known.fits(length)));
        let found = known.iter().map(|k| Candidate { tmdb: k.film.tmdb, title: k.film.title.clone(), year: k.film.year().to_owned() }).collect();
        if known.iter().any(of_year) {
            known.retain(of_year);
        }
        Ok((found, choose(known, name, length)))
    }

    pub fn film(&self, id: u64) -> Result<Film> {
        let known = self.ask(&format!("VALUES ?t {{ \"{id}\" }}"))?;
        known.into_iter().next().map(|known| known.film).ok_or_else(|| Error::NotFound("this film on Wikidata".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        (Wikidata { server }, asked)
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
}
