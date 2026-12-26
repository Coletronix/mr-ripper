//! Finding out which film a disc holds, from The Movie Database (TMDB). The user brings a key; only the words that are
//! searched for are sent.
use mrr_core::{Error, Result};
use serde::Deserialize;
use std::time::Duration;

/// Where a TMDB account shows its key.
pub const KEY_PAGE: &str = "https://www.themoviedb.org/settings/api";
pub const NOTICE: &str = "This product uses the TMDB API but is not endorsed or certified by TMDB.";

/// How far the film on a disc may be from the length TMDB gives. PAL discs run 4% fast.
const NEAR: Duration = Duration::from_secs(4 * 60);
/// How many of the found films are compared by length.
const COMPARED: usize = 5;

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
    pub studios: Vec<String>,
    pub countries: Vec<String>,
    pub tags: Vec<String>,
    /// YouTube ids.
    pub trailers: Vec<String>,
    /// Paths on TMDB's picture server.
    pub poster: Option<String>,
    pub backdrop: Option<String>,
    pub logo: Option<String>,
}

impl Film {
    pub fn year(&self) -> &str {
        self.released.get(..4).unwrap_or("")
    }
}

/// A search result: enough to tell films of one name apart.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Candidate {
    pub tmdb: u64,
    pub title: String,
    pub year: String,
}

#[derive(Clone, Debug)]
pub struct Tmdb {
    key: String,
    api: String,
    pictures: String,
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

impl RawFilm {
    fn candidate(&self) -> Candidate {
        Candidate { tmdb: self.id, title: self.title.clone(), year: self.release_date.as_deref().and_then(|d| d.get(..4)).unwrap_or("").to_owned() }
    }
    fn film(self) -> Film {
        let american = self.release_dates.results.into_iter().find(|c| c.iso_3166_1 == "US");
        // Players show PNG; some logos are only there as drawings.
        let logo = |language: Option<&str>| self.images.logos.iter().find(|p| p.iso_639_1.as_deref() == language && p.file_path.ends_with(".png"));
        let logo = logo(Some("en")).or_else(|| logo(None)).map(|p| p.file_path.clone());
        Film {
            tmdb: self.id,
            imdb: self.imdb_id.unwrap_or_default(),
            title: self.title,
            original_title: self.original_title,
            plot: self.overview.unwrap_or_default(),
            tagline: self.tagline.unwrap_or_default(),
            released: self.release_date.unwrap_or_default(),
            minutes: self.runtime.unwrap_or(0),
            rating: self.vote_average,
            age_rating: american.and_then(|c| c.release_dates.into_iter().map(|r| r.certification).find(|c| !c.is_empty())).unwrap_or_default(),
            collection: self.belongs_to_collection.map(|c| c.name).unwrap_or_default(),
            genres: names(self.genres),
            studios: names(self.production_companies),
            countries: names(self.production_countries),
            tags: names(self.keywords.keywords),
            trailers: self.videos.results.into_iter().filter(|v| v.site == "YouTube" && v.r#type == "Trailer").map(|v| v.key).collect(),
            poster: self.poster_path,
            backdrop: self.backdrop_path,
            logo,
        }
    }
}

/// Letters and digits only, so that "World: Part 2" and "WORLD PART 2" are the same.
fn plain(text: &str) -> String {
    text.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

impl Tmdb {
    /// `None` without a key.
    pub fn new(key: &str) -> Option<Self> {
        let key = key.trim();
        let (mut api, mut pictures) = ("https://api.themoviedb.org/3".to_owned(), "https://image.tmdb.org/t/p/original".to_owned());
        // A development build can be pointed at a stand-in.
        if cfg!(debug_assertions)
            && let Ok(server) = std::env::var("MRR_TMDB_SERVER")
        {
            (api, pictures) = (server.clone(), format!("{server}/t"));
        }
        (!key.is_empty()).then(|| Self { key: key.to_owned(), api, pictures })
    }

    fn agent() -> ureq::Agent {
        let config = ureq::Agent::config_builder()
            .tls_config(mrr_cdda::tls())
            .timeout_global(Some(Duration::from_secs(30)))
            .timeout_connect(Some(Duration::from_secs(8)))
            .user_agent(concat!("MrRipper/", env!("CARGO_PKG_VERSION")))
            .http_status_as_error(false)
            .build();
        ureq::Agent::new_with_config(config)
    }

    fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<String> {
        let mut request = Self::agent().get(format!("{}{path}", self.api)).query_pairs(query.iter().copied());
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
        let query = [("append_to_response", "keywords,release_dates,videos,images"), ("include_image_language", "en,null")];
        Self::parse::<RawFilm>(&self.get(&format!("/movie/{id}"), &query)?).map(RawFilm::film)
    }

    /// Searches, and says which film it is when that is beyond doubt: the length has to fit as well as the name.
    pub fn identify(&self, name: &str, year: &str, length: Duration) -> Result<(Vec<Candidate>, Option<Film>)> {
        let mut found = self.search(name, year)?;
        if found.is_empty() && !year.trim().is_empty() {
            found = self.search(name, "")?;
        }
        let mut close = Vec::new();
        for candidate in found.iter().take(COMPARED) {
            let film = self.film(candidate.tmdb)?;
            if fits(&film, length) {
                close.push(film);
            }
        }
        let film = choose(close, name);
        Ok((found, film))
    }

    /// A picture in the size it was uploaded in.
    pub fn picture(&self, path: &str) -> Result<Vec<u8>> {
        let failed = |error: ureq::Error| Error::other(format!("TMDB's picture did not arrive: {error}"));
        let mut response = Self::agent().get(format!("{}{path}", self.pictures)).call().map_err(failed)?;
        if response.status().as_u16() != 200 {
            return Err(Error::other(format!("TMDB's picture server answered with error {}", response.status().as_u16())));
        }
        response.body_mut().with_config().limit(60 << 20).read_to_vec().map_err(failed)
    }
}

fn fits(film: &Film, length: Duration) -> bool {
    let known = Duration::from_secs(u64::from(film.minutes) * 60);
    // The same film at PAL's 25 frames a second.
    let fast = known.mul_f64(24.0 / 25.0);
    film.minutes > 0 && (known.abs_diff(length) <= NEAR || fast.abs_diff(length) <= NEAR)
}

/// Of films with the right length, the one with the same name, or the only one whose name goes on from there: labels
/// are often cut short. Two of the same name leave it to the user.
fn choose(close: Vec<Film>, name: &str) -> Option<Film> {
    let wanted = plain(name);
    if wanted.is_empty() {
        return None;
    }
    let same = |film: &Film| plain(&film.title) == wanted || plain(&film.original_title) == wanted;
    let longer = |film: &Film| plain(&film.title).starts_with(&wanted);
    let only = |test: &dyn Fn(&Film) -> bool| {
        let mut fitting = close.iter().filter(|film| test(film));
        fitting.next().filter(|_| fitting.next().is_none()).cloned()
    };
    if close.iter().any(same) { only(&same) } else { only(&longer) }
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
      "keywords":{"keywords":[{"id":1,"name":"island"}]},
      "release_dates":{"results":[{"iso_3166_1":"DE","release_dates":[{"certification":"12"}]},{"iso_3166_1":"US","release_dates":[{"certification":""},{"certification":"PG-13"}]}]},
      "videos":{"results":[{"site":"YouTube","key":"abc","type":"Trailer"},{"site":"YouTube","key":"def","type":"Clip"}]},
      "images":{"logos":[{"file_path":"/l.svg","iso_639_1":"en"},{"file_path":"/l.png","iso_639_1":"en"}]}}"#;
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
                    "/search/movie" => ("200 OK", SEARCH.to_owned()),
                    "/movie/77" => ("200 OK", DETAILS.to_owned()),
                    "/movie/76" => ("200 OK", r#"{"id":76,"title":"World","runtime":124,"release_date":"2015-06-06"}"#.to_owned()),
                    "/movie/78" => ("200 OK", r#"{"id":78,"title":"World: Part 2 Uncut","runtime":null}"#.to_owned()),
                    "/configuration" => ("200 OK", "{}".to_owned()),
                    "/t/b.jpg" => ("200 OK", "backdrop".to_owned()),
                    "/t/p.jpg" => ("200 OK", "poster".to_owned()),
                    _ => ("404 Not Found", "{}".to_owned()),
                };
                log.lock().unwrap().push(path);
                write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        (Tmdb { key: "right".into(), pictures: format!("{address}/t"), api: address }, asked)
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
        assert!(asked.lock().unwrap()[0].contains("query=WORLD%20PART%202"), "{asked:?}");
        let (_, wrong_length) = tmdb.identify("World Part 2", "", Duration::from_secs(45 * 60)).unwrap();
        assert_eq!(wrong_length, None);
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
    }

    #[test]
    fn doubt_is_left_to_the_user() {
        let film = |title: &str, tmdb| Film { title: title.into(), tmdb, ..Default::default() };
        let chosen = |films: &[Film], name: &str| choose(films.to_vec(), name).map(|f| f.tmdb);
        assert_eq!(chosen(&[film("The Thing", 1), film("The Thing", 2)], "The Thing"), None, "two of one name");
        assert_eq!(chosen(&[film("The Thing", 1), film("The Thing Again", 2)], "The Thing"), Some(1));
        assert_eq!(chosen(&[film("Rise of the Cobra", 1)], "Rise of"), Some(1), "a label cut short");
        assert_eq!(chosen(&[film("Something Else", 1)], "The Thing"), None);
        assert!(fits(&Film { minutes: 100, ..Default::default() }, Duration::from_secs(96 * 60 - 200)), "PAL");
    }
}
