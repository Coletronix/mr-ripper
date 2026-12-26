//! Pregap and Hidden Track One Audio (HTOA) detection from the TOC and drive.

use mrr_core::{CancelToken, CdDrive, Result, Toc};
use serde::{Deserialize, Serialize};

/// Typical small silent pregap before track 1 on commercial CDs (00:02:32 / 00:02:33).
/// Track 1 pregaps longer than this are strong candidates for HTOA.
pub const HTOA_MIN_CANDIDATE_SECTORS: u32 = 33;

/// Amplitude threshold (out of 32768) above which pregap samples count as real audio
/// rather than digital silence or 1-LSB dither.
const HTOA_AUDIO_SAMPLE_THRESHOLD: i32 = 16;

/// Why a gap was identified from the TOC.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GapKind {
    /// Small pregap before track 1 (1..=33 sectors).
    LeadInPregap,
    /// Large pregap before track 1 (> 33 sectors), likely containing hidden audio.
    HtoaCandidate,
    /// Multi-session lead-out/lead-in gap between audio and a later data session.
    SessionBoundary,
    /// Red Book 150-sector mode-change pregap before a data track in the same session.
    ModeChange,
}

/// A gap deduced from the disc's Table of Contents.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackGap {
    pub track: u8,
    pub pregap_sectors: u32,
    pub start_lba: u32,
    pub kind: GapKind,
}

/// Result of scanning the pregap before track 1 for Hidden Track One Audio.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct HtoaInfo {
    pub start_lba: u32,
    pub sectors: u32,
    /// True when non-silent audio samples were found in `0..sectors`.
    pub has_audio: bool,
    /// Peak amplitude in `[0.0, 1.0]`.
    pub peak: f64,
}

/// Sector range `(start_lba, sectors)` before track 1 when track 1 is audio and starts past LBA 0.
pub fn htoa_range(toc: &Toc) -> Option<(u32, u32)> {
    let first = toc.entries.iter().min_by_key(|e| e.number)?;
    if first.number == 1 && first.is_audio() && first.lba > 0 {
        Some((0, first.lba))
    } else {
        None
    }
}

/// Detect all pregaps that can be inferred directly from the TOC.
///
/// Red Book TOCs record index 1 of each track; index 0 pregaps between normal audio tracks live
/// in the Q sub-channel rather than the TOC, so TOC-only detection identifies track 1's pregap
/// (including HTOA candidates), enhanced-CD session boundaries, and audio-to-data mode changes.
pub fn detect_from_toc(toc: &Toc) -> Vec<TrackGap> {
    let mut entries = toc.entries.clone();
    entries.sort_by_key(|e| e.number);

    let mut gaps = Vec::new();
    for (idx, entry) in entries.iter().enumerate() {
        if entry.number == 1 && entry.is_audio() && entry.lba > 0 {
            let kind = if entry.lba > HTOA_MIN_CANDIDATE_SECTORS {
                GapKind::HtoaCandidate
            } else {
                GapKind::LeadInPregap
            };
            gaps.push(TrackGap {
                track: entry.number,
                pregap_sectors: entry.lba,
                start_lba: 0,
                kind,
            });
        }

        if idx > 0 {
            let prev = entries[idx - 1];
            if prev.is_audio() && !entry.is_audio() {
                if let Some(fs_lo) = toc.first_session_leadout
                    && entry.lba > fs_lo
                {
                    gaps.push(TrackGap {
                        track: entry.number,
                        pregap_sectors: entry.lba - fs_lo,
                        start_lba: fs_lo,
                        kind: GapKind::SessionBoundary,
                    });
                } else if entry.lba >= 150 {
                    // Single-session mixed-mode transition requires a 2-second (150-sector) pause.
                    gaps.push(TrackGap {
                        track: entry.number,
                        pregap_sectors: 150,
                        start_lba: entry.lba - 150,
                        kind: GapKind::ModeChange,
                    });
                }
            }
        }
    }
    gaps
}

/// Scan sectors `0..track1.lba` on `drive` to determine whether Hidden Track One Audio is present.
///
/// Returns `Ok(None)` when track 1 starts at LBA 0 (no pregap before track 1) or is not audio.
pub fn detect_htoa(
    drive: &mut dyn CdDrive,
    toc: &Toc,
    cancel: &CancelToken,
) -> Result<Option<HtoaInfo>> {
    let Some((start_lba, sectors)) = htoa_range(toc) else {
        return Ok(None);
    };

    const CHUNK: u32 = 26;
    let mut max_abs: i32 = 0;
    let mut lba = start_lba;
    let end = start_lba.saturating_add(sectors);

    while lba < end {
        cancel.check()?;
        let count = (end - lba).min(CHUNK);
        let audio = drive.read_audio(lba as i32, count, false)?;
        for sample in audio.pcm.as_chunks::<2>().0 {
            let v = i32::from(i16::from_le_bytes(*sample)).abs();
            if v > max_abs {
                max_abs = v;
            }
        }
        lba += count;
    }

    Ok(Some(HtoaInfo {
        start_lba,
        sectors,
        has_audio: max_abs >= HTOA_AUDIO_SAMPLE_THRESHOLD,
        peak: f64::from(max_abs) / 32768.0,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mrr_core::TocEntry;

    #[test]
    fn toc_gaps_finds_htoa_and_enhanced_session() {
        let toc = Toc {
            entries: vec![
                TocEntry { number: 1, control: 0, lba: 15_000 },
                TocEntry { number: 2, control: 0, lba: 30_000 },
                TocEntry { number: 3, control: 4, lba: 61_400 },
            ],
            leadout: 70_000,
            first_session_leadout: Some(50_000),
        };
        assert_eq!(htoa_range(&toc), Some((0, 15_000)));

        let gaps = detect_from_toc(&toc);
        assert_eq!(gaps.len(), 2);
        assert_eq!(gaps[0].track, 1);
        assert_eq!(gaps[0].kind, GapKind::HtoaCandidate);
        assert_eq!(gaps[0].pregap_sectors, 15_000);
        assert_eq!(gaps[1].track, 3);
        assert_eq!(gaps[1].kind, GapKind::SessionBoundary);
        assert_eq!(gaps[1].pregap_sectors, 11_400);
    }
}
