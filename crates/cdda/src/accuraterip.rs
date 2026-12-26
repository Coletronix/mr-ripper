//! AccurateRip disc IDs, v1/v2 track CRCs, binary response parsing, matching, HTTP fetch,
//! curated known drive offsets, and frame-450 offset detection.

use std::collections::HashMap;
use std::fmt;
use std::ops::RangeInclusive;
use std::time::Duration;

use mrr_core::{CD_SECTOR, CancelToken, CdDrive, Error, EventSink, Result, Toc, TrackVerification};
use serde::{Deserialize, Serialize};

use crate::{BYTES_PER_SAMPLE, SAMPLES_PER_SECTOR, disc_tracks};

/// Samples skipped at the start of the first audio track (5 sectors minus 1 sample, per spec).
pub const SKIP_FIRST_SAMPLES: u64 = (5 * SAMPLES_PER_SECTOR as u64) - 1;
/// Samples skipped at the end of the last audio track (5 full sectors).
pub const SKIP_LAST_SAMPLES: u64 = 5 * SAMPLES_PER_SECTOR as u64;
/// Anchor sector index within a track used by AccurateRip's offset-finding CRC.
pub const OFFSET_FINDING_FRAME: u32 = 450;

const HEADER_BYTES: usize = 13;
const TRACK_RECORD_BYTES: usize = 9;
const MAX_RESPONSE_BYTES: u64 = 1024 * 1024;

/// AccurateRip disc identifier components.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscId {
    pub track_count: u8,
    pub disc_id_1: u32,
    pub disc_id_2: u32,
    pub cddb_id: u32,
}

impl DiscId {
    /// Compute the AccurateRip disc IDs from a disc TOC.
    ///
    /// Uses only audio tracks (and `first_session_leadout` on enhanced CDs) for `track_count`,
    /// `disc_id_1`, and `disc_id_2`. Returns `None` if the TOC has no audio tracks.
    pub fn from_toc(toc: &Toc) -> Option<Self> {
        Self::from_toc_with_cddb(toc, cddb_id(toc)?)
    }

    fn from_toc_with_cddb(toc: &Toc, cddb: u32) -> Option<Self> {
        let audio = audio_toc_offsets(toc)?;
        let count = audio.track_lbas.len();
        if count == 0 || count > 99 {
            return None;
        }

        let mut id1 = 0u32;
        let mut id2 = 0u32;
        for (idx, &lba) in audio.track_lbas.iter().enumerate() {
            let track_num = (idx + 1) as u32;
            id1 = id1.wrapping_add(lba);
            // AccurateRip clamps offset 0 to 1 in disc_id_2 so track 1 still contributes.
            id2 = id2.wrapping_add(lba.max(1).wrapping_mul(track_num));
        }
        let leadout = audio.leadout_lba;
        id1 = id1.wrapping_add(leadout);
        id2 = id2.wrapping_add(leadout.max(1).wrapping_mul((count + 1) as u32));

        Some(Self {
            track_count: count as u8,
            disc_id_1: id1,
            disc_id_2: id2,
            cddb_id: cddb,
        })
    }

    /// Build the AccurateRip database lookup URL for this disc.
    pub fn url(&self) -> String {
        let d1 = self.disc_id_1;
        format!(
            "http://www.accuraterip.com/accuraterip/{:x}/{:x}/{:x}/dBAR-{:03}-{:08x}-{:08x}-{:08x}.bin",
            d1 & 0xF,
            (d1 >> 4) & 0xF,
            (d1 >> 8) & 0xF,
            self.track_count,
            self.disc_id_1,
            self.disc_id_2,
            self.cddb_id,
        )
    }
}

impl fmt::Display for DiscId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:03}-{:08x}-{:08x}-{:08x}",
            self.track_count, self.disc_id_1, self.disc_id_2, self.cddb_id
        )
    }
}

pub(crate) struct AudioTocSummary {
    pub first_track: u8,
    pub last_track: u8,
    pub track_numbers: Vec<u8>,
    pub track_lbas: Vec<u32>,
    pub leadout_lba: u32,
}

pub(crate) fn audio_toc_offsets(toc: &Toc) -> Option<AudioTocSummary> {
    let tracks = disc_tracks(toc);
    let audio: Vec<_> = tracks.into_iter().filter(|t| t.audio).collect();
    let first = audio.first()?;
    let last = audio.last()?;

    let leadout_lba = toc
        .first_session_leadout
        .unwrap_or_else(|| last.start_lba.saturating_add(last.sectors));

    Some(AudioTocSummary {
        first_track: first.number,
        last_track: last.number,
        track_numbers: audio.iter().map(|t| t.number).collect(),
        track_lbas: audio.iter().map(|t| t.start_lba).collect(),
        leadout_lba,
    })
}

/// Compute the legacy FreeDB/CDDB disc ID over all entries in `toc`.
pub fn cddb_id(toc: &Toc) -> Option<u32> {
    let mut entries = toc.entries.clone();
    entries.sort_by_key(|e| e.number);
    cddb_id_from_offsets(entries.iter().map(|e| e.lba), toc.leadout)
}

/// Compute the FreeDB/CDDB disc ID over audio tracks only (fallback for some enhanced CDs).
pub fn cddb_id_audio_only(toc: &Toc) -> Option<u32> {
    let audio = audio_toc_offsets(toc)?;
    cddb_id_from_offsets(audio.track_lbas, audio.leadout_lba)
}

fn cddb_id_from_offsets(lbas: impl IntoIterator<Item = u32>, leadout_lba: u32) -> Option<u32> {
    let offsets: Vec<u32> = lbas.into_iter().collect();
    let first = *offsets.first()?;
    let count = offsets.len() as u32;

    let mut sum: u32 = 0;
    for lba in &offsets {
        let mut secs = (lba.saturating_add(150)) / 75;
        while secs > 0 {
            sum += secs % 10;
            secs /= 10;
        }
    }

    let first_secs = first.saturating_add(150) / 75;
    let leadout_secs = leadout_lba.saturating_add(150) / 75;
    let total_secs = leadout_secs.saturating_sub(first_secs);

    Some(((sum % 255) << 24) | ((total_secs & 0xFFFF) << 8) | (count & 0xFF))
}

/// Streaming AccurateRip v1 and v2 track CRC calculator.
#[derive(Clone, Debug)]
pub struct CrcCalculator {
    start_sample: u64,
    end_sample: u64,
    sample_idx: u64,
    crc_lo: u32,
    crc_hi: u32,
    pending: [u8; 4],
    pending_len: usize,
}

impl CrcCalculator {
    /// Create a calculator for a track with `total_samples` stereo 16-bit frames.
    ///
    /// Applies the 5-sector skip rule on the disc's first and last audio tracks (2939 samples at
    /// the start of track 1, 2940 samples at the end of the last audio track).
    pub fn new(total_samples: u64, is_first_track: bool, is_last_track: bool) -> Self {
        let start_sample = if is_first_track { SKIP_FIRST_SAMPLES } else { 0 };
        let end_sample = if is_last_track {
            total_samples.saturating_sub(SKIP_LAST_SAMPLES)
        } else {
            total_samples
        };
        Self {
            start_sample,
            end_sample,
            sample_idx: 0,
            crc_lo: 0,
            crc_hi: 0,
            pending: [0; 4],
            pending_len: 0,
        }
    }

    /// Feed stereo 16-bit little-endian PCM bytes into the calculator.
    pub fn update(&mut self, mut pcm: &[u8]) {
        if self.pending_len > 0 {
            let need = BYTES_PER_SAMPLE - self.pending_len;
            let take = need.min(pcm.len());
            self.pending[self.pending_len..self.pending_len + take].copy_from_slice(&pcm[..take]);
            self.pending_len += take;
            pcm = &pcm[take..];
            if self.pending_len == BYTES_PER_SAMPLE {
                let word = u32::from_le_bytes(self.pending);
                self.pending_len = 0;
                self.feed_sample(word);
            }
        }

        let (chunks, rem) = pcm.as_chunks::<BYTES_PER_SAMPLE>();
        for chunk in chunks {
            self.feed_sample(u32::from_le_bytes(*chunk));
        }
        if !rem.is_empty() {
            self.pending[..rem.len()].copy_from_slice(rem);
            self.pending_len = rem.len();
        }
    }

    #[inline]
    fn feed_sample(&mut self, sample: u32) {
        let idx = self.sample_idx;
        self.sample_idx += 1;
        if idx >= self.start_sample && idx < self.end_sample {
            let mult = (idx + 1) as u32;
            let prod = u64::from(sample) * u64::from(mult);
            self.crc_lo = self.crc_lo.wrapping_add(prod as u32);
            self.crc_hi = self.crc_hi.wrapping_add((prod >> 32) as u32);
        }
    }

    /// Return `(crc_v1, crc_v2)`.
    pub fn finish(self) -> (u32, u32) {
        (self.crc_lo, self.crc_lo.wrapping_add(self.crc_hi))
    }
}

/// Convenience function to compute `(crc_v1, crc_v2)` over a complete track PCM buffer.
pub fn track_crcs(pcm: &[u8], is_first_track: bool, is_last_track: bool) -> (u32, u32) {
    let total_samples = (pcm.len() / BYTES_PER_SAMPLE) as u64;
    let mut calc = CrcCalculator::new(total_samples, is_first_track, is_last_track);
    calc.update(pcm);
    calc.finish()
}

/// Compute the 1-frame (588-sample) AccurateRip offset-finding CRC over one sector of PCM.
///
/// Returns `None` if `frame_pcm.len() < CD_SECTOR`.
pub fn frame450_crc(frame_pcm: &[u8]) -> Option<u32> {
    if frame_pcm.len() < CD_SECTOR {
        return None;
    }
    let mut crc = 0u32;
    for (idx, chunk) in frame_pcm[..CD_SECTOR].as_chunks::<BYTES_PER_SAMPLE>().0.iter().enumerate() {
        let sample = u32::from_le_bytes(*chunk);
        crc = crc.wrapping_add(sample.wrapping_mul((idx + 1) as u32));
    }
    Some(crc)
}

/// One track's entry inside an AccurateRip pressing record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackEntry {
    pub confidence: u8,
    pub crc: u32,
    pub offset_crc: u32,
}

/// One pressing block from an AccurateRip `.bin` response.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pressing {
    pub track_count: u8,
    pub disc_id_1: u32,
    pub disc_id_2: u32,
    pub cddb_id: u32,
    pub tracks: Vec<TrackEntry>,
}

/// Parsed AccurateRip `.bin` response containing one or more pressings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Response {
    pub pressings: Vec<Pressing>,
}

/// Details of an AccurateRip track match.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchResult {
    pub pressing_index: usize,
    pub confidence: u32,
    /// `1` for AccurateRip v1, `2` for AccurateRip v2.
    pub version: u8,
}

impl Response {
    /// Match a track (`track_index` is 0-based within audio tracks) against all pressings.
    ///
    /// Prefers an AccurateRip v2 match over v1, picking the highest-confidence matching pressing.
    pub fn match_track(&self, track_index: usize, crc_v1: u32, crc_v2: u32) -> Option<MatchResult> {
        let mut best_v2: Option<MatchResult> = None;
        let mut best_v1: Option<MatchResult> = None;

        for (p_idx, pressing) in self.pressings.iter().enumerate() {
            let Some(entry) = pressing.tracks.get(track_index) else {
                continue;
            };
            if entry.confidence == 0 {
                continue;
            }
            let conf = u32::from(entry.confidence);
            if entry.crc == crc_v2 && best_v2.is_none_or(|b| conf > b.confidence) {
                best_v2 = Some(MatchResult { pressing_index: p_idx, confidence: conf, version: 2 });
            }
            if entry.crc == crc_v1 && best_v1.is_none_or(|b| conf > b.confidence) {
                best_v1 = Some(MatchResult { pressing_index: p_idx, confidence: conf, version: 1 });
            }
        }
        best_v2.or(best_v1)
    }

    /// Classify a track (`track_index` is 0-based within audio tracks) as a [`TrackVerification`].
    pub fn verify_track(&self, track_index: usize, crc_v1: u32, crc_v2: u32) -> TrackVerification {
        if let Some(m) = self.match_track(track_index, crc_v1, crc_v2) {
            return TrackVerification::AccurateRip {
                confidence: m.confidence,
                version: m.version,
            };
        }
        let has_entry = self.pressings.iter().any(|p| p.tracks.get(track_index).is_some());
        if has_entry {
            TrackVerification::Mismatch
        } else {
            TrackVerification::ReadOnce
        }
    }
}

/// Parse an AccurateRip binary response (`.bin`) containing one or more concatenated pressings.
pub fn parse_response(bytes: &[u8]) -> Result<Response> {
    if bytes.is_empty() {
        return Err(Error::malformed("empty AccurateRip response"));
    }

    let mut offset = 0usize;
    let mut pressings = Vec::new();
    while offset < bytes.len() {
        if bytes.len() - offset < HEADER_BYTES {
            return Err(Error::malformed("truncated AccurateRip pressing header"));
        }
        let hdr = &bytes[offset..offset + HEADER_BYTES];
        let track_count = hdr[0];
        if track_count == 0 {
            return Err(Error::malformed("AccurateRip pressing has zero tracks"));
        }
        let disc_id_1 = u32::from_le_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]);
        let disc_id_2 = u32::from_le_bytes([hdr[5], hdr[6], hdr[7], hdr[8]]);
        let cddb_id = u32::from_le_bytes([hdr[9], hdr[10], hdr[11], hdr[12]]);
        offset += HEADER_BYTES;

        let records_len = usize::from(track_count) * TRACK_RECORD_BYTES;
        if bytes.len() - offset < records_len {
            return Err(Error::malformed("truncated AccurateRip track entries"));
        }

        let mut tracks = Vec::with_capacity(usize::from(track_count));
        for rec in bytes[offset..offset + records_len].as_chunks::<TRACK_RECORD_BYTES>().0 {
            tracks.push(TrackEntry {
                confidence: rec[0],
                crc: u32::from_le_bytes([rec[1], rec[2], rec[3], rec[4]]),
                offset_crc: u32::from_le_bytes([rec[5], rec[6], rec[7], rec[8]]),
            });
        }
        offset += records_len;

        pressings.push(Pressing { track_count, disc_id_1, disc_id_2, cddb_id, tracks });
    }

    Ok(Response { pressings })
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

/// Fetch an AccurateRip response for a precomputed [`DiscId`].
///
/// Returns `Ok(None)` when the disc is not present in the AccurateRip database (HTTP 404).
pub fn fetch_by_id(id: &DiscId) -> Result<Option<Response>> {
    let url = id.url();
    let agent = http_agent();
    let mut resp = agent
        .get(&url)
        .call()
        .map_err(|e| Error::other(format!("AccurateRip request failed: {e}")))?;
    let status = resp.status().as_u16();
    if status == 404 {
        return Ok(None);
    }
    if !(200..300).contains(&status) {
        return Err(Error::other(format!("AccurateRip returned HTTP {status}")));
    }
    let body = resp
        .body_mut()
        .with_config()
        .limit(MAX_RESPONSE_BYTES)
        .read_to_vec()
        .map_err(|e| Error::other(format!("failed reading AccurateRip body: {e}")))?;
    parse_response(&body).map(Some)
}

/// Fetch an AccurateRip response for `toc`.
///
/// On enhanced CDs, tries the full-TOC CDDB ID first and falls back to the audio-only CDDB ID
/// if the two differ and the first lookup returns 404.
pub fn fetch(toc: &Toc) -> Result<Option<Response>> {
    let Some(id) = DiscId::from_toc(toc) else {
        return Ok(None);
    };
    if let Some(resp) = fetch_by_id(&id)? {
        return Ok(Some(resp));
    }
    if let Some(audio_cddb) = cddb_id_audio_only(toc)
        && audio_cddb != id.cddb_id
        && let Some(alt_id) = DiscId::from_toc_with_cddb(toc, audio_cddb)
    {
        return fetch_by_id(&alt_id);
    }
    Ok(None)
}

/// Fetch AccurateRip data without ever failing the surrounding rip; network errors are logged.
pub fn fetch_best_effort(toc: &Toc, sink: &dyn EventSink) -> Option<Response> {
    match fetch(toc) {
        Ok(resp) => resp,
        Err(err) => {
            sink.warn(&format!("AccurateRip lookup skipped: {err}"));
            None
        }
    }
}

/// A verified entry in the built-in drive read-offset table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DriveOffsetEntry {
    pub vendor: &'static str,
    pub model_substring: &'static str,
    pub offset: i32,
}

/// Small curated table of well-known optical drives with unambiguous AccurateRip read offsets.
/// Users with drives not listed here can enter an offset manually or run [`detect_offset`].
pub const KNOWN_DRIVE_OFFSETS: &[DriveOffsetEntry] = &[
    DriveOffsetEntry { vendor: "HL-DT-ST", model_substring: "WH16NS40", offset: 6 },
    DriveOffsetEntry { vendor: "HL-DT-ST", model_substring: "WH16NS60", offset: 6 },
    DriveOffsetEntry { vendor: "HL-DT-ST", model_substring: "WH14NS40", offset: 6 },
    DriveOffsetEntry { vendor: "HL-DT-ST", model_substring: "BH16NS40", offset: 6 },
    DriveOffsetEntry { vendor: "ASUS", model_substring: "BW-16D1HT", offset: 6 },
    DriveOffsetEntry { vendor: "ASUS", model_substring: "DRW-24B1ST", offset: 6 },
    DriveOffsetEntry { vendor: "PLEXTOR", model_substring: "PX-716A", offset: 30 },
    DriveOffsetEntry { vendor: "PLEXTOR", model_substring: "PX-755A", offset: 30 },
    DriveOffsetEntry { vendor: "PIONEER", model_substring: "BDR-209D", offset: 667 },
    DriveOffsetEntry { vendor: "PIONEER", model_substring: "BDR-S12U", offset: 667 },
];

/// Look up a known read-offset correction (in stereo samples) by drive vendor and model string.
pub fn known_drive_offset(vendor: &str, model: &str) -> Option<i32> {
    let v = vendor.trim().to_ascii_uppercase();
    let m = model.trim().to_ascii_uppercase();
    let combined = format!("{v} {m}");
    for entry in KNOWN_DRIVE_OFFSETS {
        let vendor_ok = v.is_empty() || v.contains(entry.vendor) || combined.contains(entry.vendor);
        if vendor_ok && combined.contains(entry.model_substring) {
            return Some(entry.offset);
        }
    }
    None
}

/// Result of automatic drive read-offset detection against an AccurateRip response.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OffsetDetection {
    /// Detected read-offset correction in stereo samples.
    pub offset: i32,
    /// Number of tracks whose frame-450 CRC matched at this offset.
    pub matching_tracks: usize,
    /// Total number of tracks long enough to be tested.
    pub tracks_checked: usize,
}

/// Search `pcm` (whose first sample corresponds to `buffer_start_sample` relative to frame 450 of
/// a track) for any sample offset in `search_range` whose 588-sample CRC matches `expected_crcs`.
pub fn detect_offset_in_pcm(
    pcm: &[u8],
    buffer_start_sample: i32,
    expected_crcs: &[u32],
    search_range: RangeInclusive<i32>,
) -> Vec<i32> {
    if expected_crcs.is_empty() {
        return Vec::new();
    }
    let mut matches = Vec::new();
    for candidate in search_range {
        let rel_sample = candidate - buffer_start_sample;
        if rel_sample < 0 {
            continue;
        }
        let byte_start = rel_sample as usize * BYTES_PER_SAMPLE;
        let Some(window) = pcm.get(byte_start..byte_start + CD_SECTOR) else {
            continue;
        };
        if let Some(crc) = frame450_crc(window)
            && expected_crcs.contains(&crc)
        {
            matches.push(candidate);
        }
    }
    matches
}

/// Detect the drive's read offset using a key disc's AccurateRip [`Response`].
///
/// Reads a small window around frame 450 of each sufficiently long audio track and checks which
/// sample shift in `search_range` (e.g. `-1200..=1200`) matches the database's `offset_crc`.
pub fn detect_offset(
    drive: &mut dyn CdDrive,
    toc: &Toc,
    response: &Response,
    search_range: RangeInclusive<i32>,
    cancel: &CancelToken,
) -> Result<Option<OffsetDetection>> {
    if response.pressings.is_empty() || search_range.is_empty() {
        return Ok(None);
    }

    let tracks: Vec<_> = disc_tracks(toc).into_iter().filter(|t| t.audio).collect();
    let min_off = *search_range.start();
    let max_off = *search_range.end();
    let lead_sectors = if min_off < 0 { (-min_off + SAMPLES_PER_SECTOR as i32 - 1) / SAMPLES_PER_SECTOR as i32 } else { 0 };
    let trail_sectors = if max_off > 0 { (max_off + SAMPLES_PER_SECTOR as i32 - 1) / SAMPLES_PER_SECTOR as i32 } else { 0 };

    let mut votes: HashMap<i32, usize> = HashMap::new();
    let mut tracks_checked = 0usize;

    for (idx, track) in tracks.iter().enumerate() {
        cancel.check()?;
        let min_required_sectors = OFFSET_FINDING_FRAME + 1 + trail_sectors as u32;
        if track.sectors < min_required_sectors {
            continue;
        }
        let expected: Vec<u32> = response
            .pressings
            .iter()
            .filter_map(|p| p.tracks.get(idx))
            .filter(|e| e.confidence > 0 && e.offset_crc != 0)
            .map(|e| e.offset_crc)
            .collect();
        if expected.is_empty() {
            continue;
        }

        let anchor_lba = track.start_lba as i32 + OFFSET_FINDING_FRAME as i32;
        let read_start = anchor_lba - lead_sectors;
        if read_start < 0 {
            continue;
        }
        let read_count = (lead_sectors + 1 + trail_sectors) as u32;
        let Ok(audio) = drive.read_audio(read_start, read_count, false) else {
            continue;
        };
        tracks_checked += 1;

        let buffer_start_sample = -lead_sectors * SAMPLES_PER_SECTOR as i32;
        let mut found = detect_offset_in_pcm(
            &audio.pcm,
            buffer_start_sample,
            &expected,
            search_range.clone(),
        );
        found.sort_unstable();
        found.dedup();
        for off in found {
            *votes.entry(off).or_insert(0) += 1;
        }
    }

    let best = votes
        .into_iter()
        .max_by(|(off_a, cnt_a), (off_b, cnt_b)| {
            cnt_a.cmp(cnt_b).then_with(|| off_b.abs().cmp(&off_a.abs()))
        });

    Ok(best.map(|(offset, matching_tracks)| OffsetDetection {
        offset,
        matching_tracks,
        tracks_checked,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mrr_core::TocEntry;

    fn guano_apes_toc() -> Toc {
        // Published python-discid / libdiscid test vector (Guano Apes - Don't Give Me Names):
        // frame offsets include the 150-sector lead-in, whereas Toc::lba is zero-based.
        let frame_offsets: [u32; 15] = [
            150, 17510, 33275, 45910, 57805, 78310, 94650, 109580, 132010, 149160, 165115, 177710,
            203325, 215555, 235590,
        ];
        Toc {
            entries: frame_offsets
                .iter()
                .enumerate()
                .map(|(i, &off)| TocEntry { number: (i + 1) as u8, control: 0, lba: off - 150 })
                .collect(),
            leadout: 258_725 - 150,
            first_session_leadout: None,
        }
    }

    #[test]
    fn cddb_id_matches_published_vector() {
        let toc = guano_apes_toc();
        assert_eq!(cddb_id(&toc), Some(0xb60d_770f));
    }

    #[test]
    fn disc_id_and_url_formatting() {
        let toc = Toc {
            entries: vec![
                TocEntry { number: 1, control: 0, lba: 0 },
                TocEntry { number: 2, control: 0, lba: 10_000 },
            ],
            leadout: 25_000,
            first_session_leadout: None,
        };
        let id = DiscId::from_toc(&toc).unwrap();
        assert_eq!(id.track_count, 2);
        // disc_id_1 = 0 + 10000 + 25000 = 35000 = 0x000088b8
        assert_eq!(id.disc_id_1, 35_000);
        // disc_id_2 = max(0, 1)*1 + 10000*2 + 25000*3 = 1 + 20000 + 75000 = 95001
        assert_eq!(id.disc_id_2, 95_001);
        assert!(id.url().starts_with("http://www.accuraterip.com/accuraterip/8/b/8/dBAR-002-000088b8-"));
    }

    #[test]
    fn crc_v1_v2_five_sector_skip_rule() {
        // 12 sectors of non-zero deterministic PCM
        let sectors = 12usize;
        let mut pcm = vec![0u8; sectors * CD_SECTOR];
        for (i, chunk) in pcm.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let val = ((i as u32).wrapping_mul(0x0103_0507)).wrapping_add(0x1122_3344);
            *chunk = val.to_le_bytes();
        }

        let (mid_v1, mid_v2) = track_crcs(&pcm, false, false);
        let (first_v1, first_v2) = track_crcs(&pcm, true, false);
        let (last_v1, last_v2) = track_crcs(&pcm, false, true);

        // First track ignores first 2939 samples, so mutating them must not change first_v1/v2.
        let mut modified_start = pcm.clone();
        for b in &mut modified_start[..SKIP_FIRST_SAMPLES as usize * 4] {
            *b ^= 0xFF;
        }
        assert_eq!(track_crcs(&modified_start, true, false), (first_v1, first_v2));
        assert_ne!(track_crcs(&modified_start, false, false), (mid_v1, mid_v2));

        // Sample index 2939 (the 2940th sample) IS included in track 1!
        let mut modified_2939 = pcm.clone();
        modified_2939[SKIP_FIRST_SAMPLES as usize * 4] ^= 0x01;
        assert_ne!(track_crcs(&modified_2939, true, false), (first_v1, first_v2));

        // Last track ignores final 2940 samples.
        let mut modified_end = pcm.clone();
        let end_keep = pcm.len() - SKIP_LAST_SAMPLES as usize * 4;
        for b in &mut modified_end[end_keep..] {
            *b ^= 0xFF;
        }
        assert_eq!(track_crcs(&modified_end, false, true), (last_v1, last_v2));
        assert_ne!(track_crcs(&modified_end, false, false), (mid_v1, mid_v2));
    }

    #[test]
    fn parses_multiple_pressings_and_matches_v2_over_v1() {
        let mut bin = Vec::new();
        // Pressing 1 (v1 entry, confidence 10)
        bin.push(2);
        bin.extend_from_slice(&0x1111_1111u32.to_le_bytes());
        bin.extend_from_slice(&0x2222_2222u32.to_le_bytes());
        bin.extend_from_slice(&0x3333_3333u32.to_le_bytes());
        bin.push(10);
        bin.extend_from_slice(&0xAAAA_0001u32.to_le_bytes());
        bin.extend_from_slice(&0x0000_0450u32.to_le_bytes());
        bin.push(10);
        bin.extend_from_slice(&0xAAAA_0002u32.to_le_bytes());
        bin.extend_from_slice(&0x0000_0451u32.to_le_bytes());
        // Pressing 2 (v2 entry, confidence 25)
        bin.push(2);
        bin.extend_from_slice(&0x1111_1111u32.to_le_bytes());
        bin.extend_from_slice(&0x2222_2222u32.to_le_bytes());
        bin.extend_from_slice(&0x3333_3333u32.to_le_bytes());
        bin.push(25);
        bin.extend_from_slice(&0xBBBB_0001u32.to_le_bytes());
        bin.extend_from_slice(&0x0000_0450u32.to_le_bytes());
        bin.push(25);
        bin.extend_from_slice(&0xBBBB_0002u32.to_le_bytes());
        bin.extend_from_slice(&0x0000_0451u32.to_le_bytes());

        let resp = parse_response(&bin).unwrap();
        assert_eq!(resp.pressings.len(), 2);
        assert_eq!(
            resp.verify_track(0, 0xAAAA_0001, 0xBBBB_0001),
            TrackVerification::AccurateRip { confidence: 25, version: 2 }
        );
        assert_eq!(
            resp.verify_track(1, 0xAAAA_0002, 0xDEAD_BEEF),
            TrackVerification::AccurateRip { confidence: 10, version: 1 }
        );
        assert_eq!(resp.verify_track(0, 0x1, 0x2), TrackVerification::Mismatch);

        // Truncated input must fail cleanly
        assert!(parse_response(&bin[..bin.len() - 1]).is_err());
    }

    #[test]
    fn known_drive_offset_lookup() {
        assert_eq!(known_drive_offset("HL-DT-ST", "BD-RE  WH16NS40"), Some(6));
        assert_eq!(known_drive_offset("PIONEER", "BD-RW   BDR-209D"), Some(667));
        assert_eq!(known_drive_offset("PLEXTOR", "DVDR   PX-716A"), Some(30));
        assert_eq!(known_drive_offset("UNKNOWN", "MODEL-XYZ"), None);
    }
}
