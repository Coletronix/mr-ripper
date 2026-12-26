//! Finding out which film a disc holds, so that Jellyfin takes it for the right one. Wikidata answers that for everybody;
//! with the user's key, TMDB also gives the description and pictures.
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

/// A film with everything a disc is compared with.
#[derive(Clone, Debug, Default)]
struct Known {
    film: Film,
    /// All it is called.
    names: Vec<String>,
    /// More than one when there are several cuts.
    minutes: Vec<u32>,
}

impl From<Film> for Known {
    fn from(film: Film) -> Self {
        Self { names: vec![film.title.clone(), film.original_title.clone()], minutes: vec![film.minutes], film }
    }
}

impl Known {
    fn fits(&self, length: Duration) -> bool {
        self.minutes.iter().filter(|&&minutes| minutes > 0).any(|&minutes| {
            let known = Duration::from_secs(u64::from(minutes) * 60);
            // PAL discs play the same film at 25 frames a second.
            let fast = known.mul_f64(24.0 / 25.0);
            known.abs_diff(length) <= NEAR || fast.abs_diff(length) <= NEAR
        })
    }
}

/// Where films are looked up.
#[derive(Clone, Debug)]
pub enum Database {
    Wikidata(Wikidata),
    Tmdb(Tmdb),
}

impl Database {
    /// Searches, and says which film it is when that is beyond doubt: the length has to fit as well as the name.
    pub fn identify(&self, name: &str, year: &str, length: Duration) -> Result<(Vec<Candidate>, Option<Film>)> {
        match self {
            Self::Wikidata(database) => database.identify(name, year, length),
            Self::Tmdb(database) => database.identify(name, year, length),
        }
    }

    /// The film with this number at TMDB, which both know.
    pub fn film(&self, id: u64) -> Result<Film> {
        match self {
            Self::Wikidata(database) => database.film(id),
            Self::Tmdb(database) => database.film(id),
        }
    }

    /// The source of descriptions and pictures, if this is it.
    pub fn tmdb(&self) -> Option<&Tmdb> {
        if let Self::Tmdb(database) = self { Some(database) } else { None }
    }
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

/// Letters and digits only, and no small words, so that "The World: Part 2" and "WORLD PART 2" are the same.
fn plain(text: &str) -> String {
    let words = text.split_whitespace().map(|word| word.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect::<String>());
    words.filter(|word| !matches!(word.as_str(), "the" | "a" | "an" | "and")).collect()
}

/// Of the films with the right length, the one with the same name, or the only one whose name goes on from there: labels
/// are often cut short. Two of the same name leave it to the user.
fn choose(mut known: Vec<Known>, name: &str, length: Duration) -> Option<Film> {
    let wanted = plain(name);
    if wanted.is_empty() {
        return None;
    }
    known.retain(|film| film.fits(length));
    let same = |film: &Known| film.names.iter().any(|name| plain(name) == wanted);
    let longer = |film: &Known| film.names.iter().any(|name| plain(name).starts_with(&wanted));
    let only = |test: &dyn Fn(&Known) -> bool| {
        let mut fitting = known.iter().filter(|film| test(film));
        fitting.next().filter(|_| fitting.next().is_none()).map(|known| known.film.clone())
    };
    if known.iter().any(same) { only(&same) } else { only(&longer) }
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
    }

    #[test]
    fn lengths_of_every_cut_and_of_pal_fit() {
        let known = |minutes: &[u32]| Known { minutes: minutes.to_vec(), ..Default::default() };
        assert!(known(&[100]).fits(Duration::from_secs(96 * 60 - 200)), "PAL");
        assert!(known(&[89, 94]).fits(Duration::from_secs(97 * 60)));
        assert!(!known(&[89]).fits(Duration::from_secs(97 * 60)));
        assert!(!known(&[0]).fits(Duration::from_secs(60)), "an unknown length");
    }
}
