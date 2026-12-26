//! MusicBrainz Disc ID calculation, WS/2 JSON release lookup (with TOC fallback and 1 req/s rate
//! limiting), and Cover Art Archive front-500 fetching.

use std::fmt::Write;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use mrr_core::{Album, Error, Result, Toc, TrackMeta};
use serde::Deserialize;

use crate::accuraterip::audio_toc_offsets;
use crate::crc::sha1;

const MAX_JSON_BYTES: u64 = 4 * 1024 * 1024;
const MAX_COVER_BYTES: u64 = 10 * 1024 * 1024;
const MIN_REQUEST_INTERVAL: Duration = Duration::from_secs(1);

static LAST_MB_REQUEST: Mutex<Option<Instant>> = Mutex::new(None);

/// Compute the 28-character MusicBrainz Disc ID (SHA-1 + URL-safe `.`, `_`, `-` Base64).
///
/// Excludes non-audio tracks and uses `first_session_leadout` on enhanced CDs.
/// Returns `None` if the TOC has no audio tracks.
pub fn disc_id(toc: &Toc) -> Option<String> {
    let audio = audio_toc_offsets(toc)?;
    if audio.track_lbas.is_empty() || audio.last_track > 99 {
        return None;
    }

    let mut offsets = [0u32; 100];
    offsets[0] = audio.leadout_lba.saturating_add(150);
    for (&num, &lba) in audio.track_numbers.iter().zip(&audio.track_lbas) {
        if (1..=99).contains(&num) {
            offsets[usize::from(num)] = lba.saturating_add(150);
        }
    }

    let mut input = String::with_capacity(4 + 100 * 8);
    let _ = write!(input, "{:02X}{:02X}", audio.first_track, audio.last_track);
    for off in offsets {
        let _ = write!(input, "{off:08X}");
    }

    let digest = sha1(input.as_bytes());
    Some(encode_mb_base64(&digest))
}

/// Build the MusicBrainz WS/2 `toc` query parameter value (`first+last+leadout+t1+t2+...`).
pub fn toc_param(toc: &Toc) -> Option<String> {
    let audio = audio_toc_offsets(toc)?;
    let mut parts = Vec::with_capacity(audio.track_lbas.len() + 3);
    parts.push(audio.first_track.to_string());
    parts.push(audio.last_track.to_string());
    parts.push(audio.leadout_lba.saturating_add(150).to_string());
    for lba in audio.track_lbas {
        parts.push(lba.saturating_add(150).to_string());
    }
    Some(parts.join("+"))
}

/// Build the MusicBrainz WS/2 lookup URL for a Disc ID with optional TOC fallback.
pub fn lookup_url(disc_id: &str, toc_query: Option<&str>) -> String {
    let mut url = format!(
        "https://musicbrainz.org/ws/2/discid/{disc_id}?fmt=json&inc=recordings+artist-credits+labels"
    );
    if let Some(toc) = toc_query
        && !toc.is_empty()
    {
        url.push_str("&toc=");
        url.push_str(toc);
    }
    url
}

/// Build the Cover Art Archive `front-500` URL for a MusicBrainz release MBID.
pub fn cover_art_url(release_mbid: &str) -> String {
    format!("https://coverartarchive.org/release/{release_mbid}/front-500")
}

/// Enforce MusicBrainz's 1 request per second rate limit.
fn wait_rate_limit() {
    let mut guard = LAST_MB_REQUEST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(prev) = *guard {
        let elapsed = prev.elapsed();
        if elapsed < MIN_REQUEST_INTERVAL {
            std::thread::sleep(MIN_REQUEST_INTERVAL - elapsed);
        }
    }
    *guard = Some(Instant::now());
}

fn http_agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .tls_config(crate::tls())
        .timeout_global(Some(Duration::from_secs(10)))
        .timeout_connect(Some(Duration::from_secs(5)))
        .user_agent(format!("MrRipper/{}", env!("CARGO_PKG_VERSION")))
        .http_status_as_error(false)
        .build();
    ureq::Agent::new_with_config(config)
}

/// Look up matching releases on MusicBrainz WS/2 by Disc ID with TOC fallback.
///
/// Returns every matching release as an [`Album`] so the UI can let the user pick the right
/// pressing. Returns an empty `Vec` on HTTP 404 (not found).
pub fn lookup(toc: &Toc) -> Result<Vec<Album>> {
    let Some(id) = disc_id(toc) else {
        return Ok(Vec::new());
    };
    let toc_q = toc_param(toc);
    let lengths_ms: Vec<u32> =
        crate::disc_tracks(toc).iter().filter(|t| t.audio).map(|t| t.duration().as_millis() as u32).collect();

    // Passing `&toc=` to `/ws/2/discid/{id}` causes MusicBrainz to match the exact Disc ID first
    // and automatically fall back to fuzzy TOC matching if the Disc ID is unknown.
    let url = lookup_url(&id, toc_q.as_deref());
    let agent = http_agent();
    let mut attempt = 0;
    let (mut resp, status) = loop {
        wait_rate_limit();
        let resp = agent
            .get(&url)
            .header("Accept", "application/json")
            .call()
            .map_err(|e| Error::other(format!("MusicBrainz request failed: {e}")))?;
        let status = resp.status().as_u16();
        // 503 is how the server says it is busy or was asked too quickly.
        if status != 503 || attempt == 3 {
            break (resp, status);
        }
        attempt += 1;
        std::thread::sleep(Duration::from_secs(attempt));
    };
    if status == 404 {
        return Ok(Vec::new());
    }
    if !(200..300).contains(&status) {
        return Err(Error::other(format!("MusicBrainz returned HTTP {status}")));
    }
    let body = resp
        .body_mut()
        .with_config()
        .limit(MAX_JSON_BYTES)
        .read_to_string()
        .map_err(|e| Error::other(format!("failed reading MusicBrainz response: {e}")))?;

    parse_releases_json(&body, Some(&id), &lengths_ms)
}

/// Fetch the 500px front cover image from the Cover Art Archive for a release MBID.
///
/// Returns `Ok(None)` when no front cover is available (HTTP 404).
pub fn fetch_cover(release_mbid: &str) -> Result<Option<Vec<u8>>> {
    if release_mbid.trim().is_empty() {
        return Ok(None);
    }
    let url = cover_art_url(release_mbid.trim());
    let agent = http_agent();
    let mut resp = agent
        .get(&url)
        .call()
        .map_err(|e| Error::other(format!("Cover Art Archive request failed: {e}")))?;
    let status = resp.status().as_u16();
    if status == 404 {
        return Ok(None);
    }
    if !(200..300).contains(&status) {
        return Err(Error::other(format!("Cover Art Archive returned HTTP {status}")));
    }
    let bytes = resp
        .body_mut()
        .with_config()
        .limit(MAX_COVER_BYTES)
        .read_to_vec()
        .map_err(|e| Error::other(format!("failed reading Cover Art Archive body: {e}")))?;
    Ok(Some(bytes))
}

/// How far a track's length may be off and still be the same album in another pressing.
const TOLERANCE_MS: u32 = 4000;

/// Parse a MusicBrainz WS/2 discid or TOC lookup JSON payload into candidate [`Album`]s.
///
/// `lengths_ms` are the lengths of the disc's audio tracks. For a disc it does not know, the server also offers
/// albums that merely have as many tracks; those are left out.
pub fn parse_releases_json(
    json: &str,
    target_disc_id: Option<&str>,
    lengths_ms: &[u32],
) -> Result<Vec<Album>> {
    let target_audio_tracks = (!lengths_ms.is_empty()).then_some(lengths_ms.len());
    let parsed: MbLookupResponse = serde_json::from_str(json)
        .map_err(|e| Error::malformed(format!("invalid MusicBrainz JSON: {e}")))?;

    let mut albums = Vec::with_capacity(parsed.releases.len());
    for release in parsed.releases {
        let album_artist = join_artist_credits(&release.artist_credit);
        let label = release
            .label_info
            .iter()
            .filter_map(|li| li.label.as_ref())
            .map(|l| l.name.trim())
            .find(|n| !n.is_empty())
            .unwrap_or("")
            .to_owned();
        let disc_total = release.media.len() as u32;

        // Choose the medium matching the Disc ID, else matching track count, else the first medium.
        let chosen_medium = release
            .media
            .iter()
            .find(|m| {
                target_disc_id.is_some_and(|want| m.discs.iter().any(|d| d.id == want))
            })
            .or_else(|| {
                target_audio_tracks.and_then(|want| {
                    release
                        .media
                        .iter()
                        .find(|m| m.tracks.len() == want || m.track_count == Some(want as u32))
                })
            })
            .or_else(|| release.media.first());

        let same_disc = chosen_medium.is_some_and(|m| target_disc_id.is_some_and(|want| m.discs.iter().any(|d| d.id == want)));
        let similar = chosen_medium.is_some_and(|m| {
            m.tracks.iter().zip(lengths_ms).all(|(t, &ours)| t.length.is_none_or(|theirs| theirs.abs_diff(ours) <= TOLERANCE_MS))
        });
        if !same_disc && !similar {
            continue;
        }

        let (disc_number, tracks) = match chosen_medium {
            Some(m) => {
                let mut track_list = Vec::with_capacity(m.tracks.len());
                for (i, t) in m.tracks.iter().enumerate() {
                    let number = t
                        .position
                        .or_else(|| t.number.as_deref().and_then(|s| s.parse::<u32>().ok()))
                        .unwrap_or((i + 1) as u32) as u8;
                    let title = if !t.title.is_empty() {
                        t.title.clone()
                    } else {
                        t.recording.as_ref().map(|r| r.title.clone()).unwrap_or_default()
                    };
                    let track_artist = {
                        let direct = join_artist_credits(&t.artist_credit);
                        if !direct.is_empty() {
                            direct
                        } else if let Some(rec) = &t.recording {
                            let rec_artist = join_artist_credits(&rec.artist_credit);
                            if !rec_artist.is_empty() {
                                rec_artist
                            } else {
                                album_artist.clone()
                            }
                        } else {
                            album_artist.clone()
                        }
                    };
                    let isrc = t
                        .recording
                        .as_ref()
                        .and_then(|r| r.isrcs.first())
                        .cloned()
                        .unwrap_or_default();
                    track_list.push(TrackMeta { number, title, artist: track_artist, isrc });
                }
                (m.position.unwrap_or(1), track_list)
            }
            None => (1, Vec::new()),
        };

        albums.push(Album {
            title: release.title,
            artist: album_artist,
            date: release.date.unwrap_or_default(),
            genre: String::new(),
            label,
            barcode: release.barcode.unwrap_or_default(),
            country: release.country.unwrap_or_default(),
            disc_number,
            disc_total: disc_total.max(1),
            tracks,
            musicbrainz_release: release.id,
            cover: None,
        });
    }

    Ok(albums)
}

fn join_artist_credits(credits: &[MbArtistCredit]) -> String {
    let mut out = String::new();
    for credit in credits {
        if !credit.name.is_empty() {
            out.push_str(&credit.name);
        } else if let Some(artist) = &credit.artist {
            out.push_str(&artist.name);
        }
        if let Some(join) = &credit.joinphrase {
            out.push_str(join);
        }
    }
    out
}

/// MusicBrainz custom Base64 alphabet: standard Base64 with `+ -> .`, `/ -> _`, `= -> -`.
fn encode_mb_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789._";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 { u32::from(chunk[1]) } else { 0 };
        let b2 = if chunk.len() > 2 { u32::from(chunk[2]) } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;

        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('-');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3F) as usize] as char);
        } else {
            out.push('-');
        }
    }
    out
}

#[derive(Deserialize)]
struct MbLookupResponse {
    #[serde(default)]
    releases: Vec<MbRelease>,
}

#[derive(Deserialize)]
struct MbRelease {
    #[serde(default)]
    id: String,
    #[serde(default)]
    title: String,
    date: Option<String>,
    country: Option<String>,
    barcode: Option<String>,
    #[serde(default, rename = "artist-credit")]
    artist_credit: Vec<MbArtistCredit>,
    #[serde(default, rename = "label-info")]
    label_info: Vec<MbLabelInfo>,
    #[serde(default)]
    media: Vec<MbMedium>,
}

#[derive(Deserialize)]
struct MbArtistCredit {
    #[serde(default)]
    name: String,
    joinphrase: Option<String>,
    artist: Option<MbArtist>,
}

#[derive(Deserialize)]
struct MbArtist {
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct MbLabelInfo {
    label: Option<MbLabel>,
}

#[derive(Deserialize)]
struct MbLabel {
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct MbMedium {
    position: Option<u32>,
    #[serde(rename = "track-count")]
    track_count: Option<u32>,
    #[serde(default)]
    discs: Vec<MbDisc>,
    #[serde(default)]
    tracks: Vec<MbTrack>,
}

#[derive(Deserialize)]
struct MbDisc {
    #[serde(default)]
    id: String,
}

#[derive(Deserialize)]
struct MbTrack {
    /// Milliseconds.
    length: Option<u32>,
    position: Option<u32>,
    number: Option<String>,
    #[serde(default)]
    title: String,
    #[serde(default, rename = "artist-credit")]
    artist_credit: Vec<MbArtistCredit>,
    recording: Option<MbRecording>,
}

#[derive(Deserialize)]
struct MbRecording {
    #[serde(default)]
    title: String,
    #[serde(default, rename = "artist-credit")]
    artist_credit: Vec<MbArtistCredit>,
    #[serde(default)]
    isrcs: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use mrr_core::TocEntry;

    #[test]
    fn disc_id_matches_published_libdiscid_vector() {
        // Published python-discid / libdiscid test vector: Guano Apes - Don't Give Me Names
        // 15 tracks, leadout frame 258725, expected Disc ID: TqvKjMu7dMliSfmVEBtrL7sBSno-
        let frame_offsets: [u32; 15] = [
            150, 17510, 33275, 45910, 57805, 78310, 94650, 109580, 132010, 149160, 165115, 177710,
            203325, 215555, 235590,
        ];
        let toc = Toc {
            entries: frame_offsets
                .iter()
                .enumerate()
                .map(|(i, &off)| TocEntry { number: (i + 1) as u8, control: 0, lba: off - 150 })
                .collect(),
            leadout: 258_725 - 150,
            first_session_leadout: None,
        };
        assert_eq!(disc_id(&toc).as_deref(), Some("TqvKjMu7dMliSfmVEBtrL7sBSno-"));
        assert_eq!(
            toc_param(&toc).as_deref(),
            Some("1+15+258725+150+17510+33275+45910+57805+78310+94650+109580+132010+149160+165115+177710+203325+215555+235590")
        );
    }

    #[test]
    fn disc_id_uses_first_session_leadout_for_enhanced_cd() {
        let toc = Toc {
            entries: vec![
                TocEntry { number: 1, control: 0, lba: 0 },
                TocEntry { number: 2, control: 0, lba: 10_000 },
                TocEntry { number: 3, control: 4, lba: 31_400 },
            ],
            leadout: 50_000,
            first_session_leadout: Some(20_000),
        };
        let audio_only = Toc {
            entries: vec![
                TocEntry { number: 1, control: 0, lba: 0 },
                TocEntry { number: 2, control: 0, lba: 10_000 },
            ],
            leadout: 20_000,
            first_session_leadout: None,
        };
        assert_eq!(disc_id(&toc), disc_id(&audio_only));
    }

    #[test]
    fn parses_multiple_releases_and_selects_matching_medium() {
        let json = r#"{
          "id": "TqvKjMu7dMliSfmVEBtrL7sBSno-",
          "releases": [
            {
              "id": "11111111-1111-1111-1111-111111111111",
              "title": "Double Disc Set",
              "date": "2000-05-02",
              "country": "DE",
              "barcode": "743217508722",
              "artist-credit": [
                { "name": "Guano Apes", "joinphrase": "" }
              ],
              "label-info": [
                { "label": { "name": "GUN Records" } }
              ],
              "media": [
                {
                  "position": 1,
                  "track-count": 2,
                  "discs": [{ "id": "other-disc-id" }],
                  "tracks": [
                    { "position": 1, "title": "Wrong Disc Track 1" },
                    { "position": 2, "title": "Wrong Disc Track 2" }
                  ]
                },
                {
                  "position": 2,
                  "track-count": 2,
                  "discs": [{ "id": "TqvKjMu7dMliSfmVEBtrL7sBSno-" }],
                  "tracks": [
                    {
                      "position": 1,
                      "title": "Innocent Greed",
                      "recording": { "title": "Innocent Greed", "isrcs": ["DEBS70000001"] }
                    },
                    {
                      "position": 2,
                      "title": "No Speech",
                      "artist-credit": [
                        { "name": "Guano Apes", "joinphrase": " feat. " },
                        { "name": "Guest", "joinphrase": "" }
                      ],
                      "recording": { "title": "No Speech", "isrcs": [] }
                    }
                  ]
                }
              ]
            },
            {
              "id": "22222222-2222-2222-2222-222222222222",
              "title": "Reissue",
              "date": "2001",
              "country": "US",
              "artist-credit": [{ "name": "Guano Apes" }],
              "media": [
                {
                  "position": 1,
                  "track-count": 2,
                  "discs": [],
                  "tracks": [
                    { "position": 1, "title": "Track A" },
                    { "position": 2, "title": "Track B" }
                  ]
                }
              ]
            }
          ]
        }"#;

        let albums = parse_releases_json(json, Some("TqvKjMu7dMliSfmVEBtrL7sBSno-"), &[0, 0]).unwrap();
        assert_eq!(albums.len(), 2);
        assert_eq!(albums[0].title, "Double Disc Set");
        assert_eq!(albums[0].label, "GUN Records");
        assert_eq!(albums[0].disc_number, 2);
        assert_eq!(albums[0].disc_total, 2);
        assert_eq!(albums[0].tracks.len(), 2);
        assert_eq!(albums[0].tracks[0].title, "Innocent Greed");
        assert_eq!(albums[0].tracks[0].isrc, "DEBS70000001");
        assert_eq!(albums[0].tracks[1].artist, "Guano Apes feat. Guest");
        assert_eq!(albums[1].title, "Reissue");
        assert_eq!(
            cover_art_url(&albums[0].musicbrainz_release),
            "https://coverartarchive.org/release/11111111-1111-1111-1111-111111111111/front-500"
        );
    }

    #[test]
    fn albums_with_other_track_lengths_are_left_out() {
        let json = r#"{"releases": [
          {"id": "1", "title": "Same album, other pressing", "media": [{"tracks": [{"title": "a", "length": 15500}, {"title": "b"}]}]},
          {"id": "2", "title": "Two songs as well", "media": [{"tracks": [{"title": "a", "length": 15000}, {"title": "b", "length": 8000}]}]}]}"#;
        let albums = parse_releases_json(json, Some("unknown"), &[15_000, 18_000]).unwrap();
        assert_eq!(albums.iter().map(|a| a.musicbrainz_release.as_str()).collect::<Vec<_>>(), ["1"]);
    }
}
