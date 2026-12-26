//! Human-readable CD extraction log with a verifiable SHA-256 checksum line.

use std::fmt::Write;

use mrr_core::{Album, Toc, TrackVerification};

use crate::{RipMode, RipReport, accuraterip, crc::sha256_hex_upper, cuesheet::lba_to_msf, disc_tracks, musicbrainz};

const CHECKSUM_PREFIX: &str = "==== Log checksum SHA-256: ";
const CHECKSUM_SUFFIX: &str = " ====";

/// Render a complete extraction log ending with a SHA-256 integrity checksum line.
pub fn format(
    report: &RipReport,
    toc: &Toc,
    album: Option<&Album>,
    ar_response: Option<&accuraterip::Response>,
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Mr. Ripper extraction log (v{})", env!("CARGO_PKG_VERSION"));
    let _ = writeln!(out, "================================================================");

    if let Some(alb) = album {
        if !alb.artist.is_empty() || !alb.title.is_empty() {
            let _ = writeln!(out, "Album        : {} - {}", alb.artist, alb.title);
        }
        if !alb.date.is_empty() {
            let _ = writeln!(out, "Date         : {}", alb.date);
        }
        if !alb.musicbrainz_release.is_empty() {
            let _ = writeln!(out, "MusicBrainz  : {}", alb.musicbrainz_release);
        }
    }

    let drive_name = format!("{} {}", report.drive_vendor, report.drive_model);
    let _ = writeln!(out, "Drive        : {}", drive_name.trim());
    let _ = writeln!(out, "Rip mode     : {}", mode_label(report.mode));
    let _ = writeln!(out, "Read offset  : {:+} samples", report.read_offset);
    let _ = writeln!(out, "C2 pointers  : {}", if report.used_c2 { "Used" } else { "Not used" });
    let _ = writeln!(out, "Test & Copy  : {}", if report.test_and_copy { "Enabled" } else { "Disabled" });
    let _ = writeln!(out, "Overread     : {}", if report.overread { "Enabled" } else { "Disabled" });

    if let Some(ar_id) = accuraterip::DiscId::from_toc(toc) {
        let _ = writeln!(out, "AccurateRip  : {ar_id}");
    }
    if let Some(mb_id) = musicbrainz::disc_id(toc) {
        let _ = writeln!(out, "MB Disc ID   : {mb_id}");
    }
    if let Some(resp) = ar_response {
        let _ = writeln!(out, "AR pressings : {}", resp.pressings.len());
    }

    // TOC summary table
    let tracks = disc_tracks(toc);
    let _ = writeln!(out);
    let _ = writeln!(out, "TOC of the extracted CD");
    let _ = writeln!(out, "  Track |  Start   |  Length  | Start sector |  End sector  | Type");
    let _ = writeln!(out, "  ------+----------+----------+--------------+--------------+------");
    for t in &tracks {
        let end_sector = t.start_lba.saturating_add(t.sectors).saturating_sub(1);
        let kind = if t.audio { "Audio" } else { "Data" };
        let _ = writeln!(
            out,
            "   {:>2}   | {} | {} | {:>12} | {:>12} | {kind}",
            t.number,
            lba_to_msf(t.start_lba),
            lba_to_msf(t.sectors),
            t.start_lba,
            if t.sectors == 0 { t.start_lba } else { end_sector },
        );
    }

    // Per-track extraction results
    let _ = writeln!(out);
    let _ = writeln!(out, "Track extraction results");
    let _ = writeln!(out, "----------------------------------------------------------------");
    for tr in &report.tracks {
        let title = album
            .and_then(|a| a.tracks.iter().find(|m| m.number == tr.track))
            .map(|m| m.title.as_str())
            .filter(|s| !s.is_empty());
        if tr.track == 0 {
            let _ = writeln!(out, "Track 00 (HTOA)");
        } else if let Some(name) = title {
            let _ = writeln!(out, "Track {:02} - {name}", tr.track);
        } else {
            let _ = writeln!(out, "Track {:02}", tr.track);
        }
        let _ = writeln!(
            out,
            "  Length       : {} ({} sectors, {} samples)",
            lba_to_msf(tr.sectors),
            tr.sectors,
            tr.samples
        );
        let _ = writeln!(out, "  Peak level   : {:.1} %", tr.peak * 100.0);
        let _ = writeln!(out, "  Extraction   : {:.1}x ({:.2}s)", tr.speed_x, tr.duration_secs);
        if let Some(test_crc) = tr.test_crc32 {
            let _ = writeln!(out, "  Test CRC     : {test_crc:08X}");
        }
        let _ = writeln!(out, "  Copy CRC     : {:08X} (no-null {:08X})", tr.crc32, tr.crc32_no_null);
        let _ = writeln!(
            out,
            "  AccurateRip  : v1 {:08X} / v2 {:08X}",
            tr.accuraterip_v1, tr.accuraterip_v2
        );
        let _ = writeln!(
            out,
            "  Re-reads     : {} (recovered {} sectors, unresolved {} sectors)",
            tr.rereads, tr.recovered_sectors, tr.bad_sectors
        );
        let _ = writeln!(out, "  Status       : {}", verification_label(&tr.verification));
        let _ = writeln!(out);
    }

    // Overall summary
    let _ = writeln!(out, "Summary");
    let _ = writeln!(out, "----------------------------------------------------------------");
    let _ = writeln!(out, "  Tracks ripped : {}", report.tracks.len());
    let _ = writeln!(out, "  Total rereads : {}", report.total_rereads);
    let _ = writeln!(out, "  Bad sectors   : {}", report.total_bad_sectors);
    let _ = writeln!(out, "  Total time    : {:.2}s", report.duration_secs);
    let overall = if report.total_bad_sectors > 0 {
        "Completed with unreadable/unresolved sectors"
    } else if report
        .tracks
        .iter()
        .any(|t| matches!(t.verification, TrackVerification::Mismatch))
    {
        "Completed with verification mismatches"
    } else {
        "No errors occurred"
    };
    let _ = writeln!(out, "  Result        : {overall}");
    let _ = writeln!(out);

    let checksum = sha256_hex_upper(out.as_bytes());
    let _ = writeln!(out, "{CHECKSUM_PREFIX}{checksum}{CHECKSUM_SUFFIX}");
    out
}

/// Verify the trailing SHA-256 checksum line of a log produced by [`format`].
pub fn verify(log_text: &str) -> bool {
    let normalized = log_text.replace("\r\n", "\n");
    let trimmed = normalized.trim_end_matches('\n');
    let Some(last_nl) = trimmed.rfind('\n') else {
        return false;
    };
    let body = &trimmed[..=last_nl];
    let footer = &trimmed[last_nl + 1..];

    let Some(rest) = footer.strip_prefix(CHECKSUM_PREFIX) else {
        return false;
    };
    let Some(expected_hex) = rest.strip_suffix(CHECKSUM_SUFFIX) else {
        return false;
    };
    if expected_hex.len() != 64 {
        return false;
    }

    let actual_hex = sha256_hex_upper(body.as_bytes());
    actual_hex.eq_ignore_ascii_case(expected_hex)
}

fn mode_label(mode: RipMode) -> &'static str {
    match mode {
        RipMode::Fast => "Fast (single pass)",
        RipMode::Secure => "Secure",
        RipMode::Paranoid => "Paranoid",
    }
}

fn verification_label(status: &TrackVerification) -> String {
    match status {
        TrackVerification::AccurateRip { confidence, version } => {
            format!("Accurately ripped (AccurateRip v{version}, confidence {confidence})")
        }
        TrackVerification::TestAndCopy => "Test & Copy CRCs match".to_owned(),
        TrackVerification::ReadOnce => "Read without reported errors".to_owned(),
        TrackVerification::Mismatch => "Checksum mismatch (differs from AccurateRip or test pass)".to_owned(),
        TrackVerification::Errors { sectors } => {
            format!("Unresolved read errors ({sectors} sectors)")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TrackResult;
    use mrr_core::TocEntry;

    #[test]
    fn log_format_and_verify_roundtrip_and_tamper_detection() {
        let toc = Toc {
            entries: vec![TocEntry { number: 1, control: 0, lba: 0 }],
            leadout: 1000,
            first_session_leadout: None,
        };
        let report = RipReport {
            drive_vendor: "HL-DT-ST".into(),
            drive_model: "BD-RE WH16NS40".into(),
            read_offset: 6,
            mode: RipMode::Secure,
            used_c2: true,
            test_and_copy: true,
            overread: false,
            tracks: vec![TrackResult {
                track: 1,
                start_lba: 0,
                sectors: 1000,
                samples: 588_000,
                crc32: 0x1234_5678,
                crc32_no_null: 0x8765_4321,
                test_crc32: Some(0x1234_5678),
                peak: 0.985,
                accuraterip_v1: 0xAABB_CCDD,
                accuraterip_v2: 0x1122_3344,
                rereads: 2,
                recovered_sectors: 1,
                bad_sectors: 0,
                verification: TrackVerification::AccurateRip { confidence: 42, version: 2 },
                speed_x: 12.5,
                duration_secs: 1.07,
            }],
            total_rereads: 2,
            total_bad_sectors: 0,
            duration_secs: 1.07,
        };

        let text = format(&report, &toc, None, None);
        assert!(verify(&text));
        // Windows CRLF line endings still verify cleanly
        assert!(verify(&text.replace('\n', "\r\n")));
        // Any single-character edit invalidates the checksum
        let tampered = text.replacen("12345678", "12345679", 1);
        assert!(!verify(&tampered));
    }
}
