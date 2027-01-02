//! Secure CD-DA ripper: track boundary & read-offset correction, Fast/Secure/Paranoid modes,
//! overlap jitter alignment, C2 error checking, cache-defeating re-reads, per-sector majority
//! voting, and Test & Copy verification.

use std::time::{Duration, Instant};

use mrr_core::{
    AudioTrack, C2_BYTES, CD_SECTOR, CancelToken, CdAudio, CdDrive, Error, Event, EventSink,
    Presence, Progress, Result, SpeedEma, Toc, TrackVerification,
};
use serde::{Deserialize, Serialize};

use crate::{
    BYTES_PER_SAMPLE, SAMPLES_PER_SECTOR, accuraterip,
    crc::{Crc32, Crc32NoNull},
};

const BLOCK_SECTORS: u32 = 26;
const OVERLAP_SECTORS: u32 = 2;
const MAX_JITTER_SAMPLES: i32 = SAMPLES_PER_SECTOR as i32; // +/- 1 full sector
const PROGRESS_INTERVAL: Duration = Duration::from_millis(125);
const CD_1X_BYTES_PER_SEC: f64 = 176_400.0;

/// Extraction security mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RipMode {
    /// Single read per block with no overlap or re-reads.
    Fast,
    /// Overlap comparison + C2 pointers (or dual-pass when C2 is off/unsupported) + cache-defeating
    /// per-sector majority re-reads for suspect sectors.
    #[default]
    Secure,
    /// Always reads every block twice with cache defeat and C2 checking, requiring stricter
    /// per-sector agreement on re-reads.
    Paranoid,
}

/// Configuration for [`rip`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RipOptions {
    /// Drive read-offset correction in stereo samples (positive shifts forward into lead-out,
    /// negative shifts backward into lead-in).
    pub read_offset: i32,
    pub mode: RipMode,
    /// Maximum number of cache-defeating re-reads per suspect sector before marking it unresolved.
    pub max_rereads: u32,
    /// Request and inspect C2 error pointers when supported by the drive.
    pub use_c2: bool,
    /// Read every track twice and compare their EAC CRC-32 values.
    pub test_and_copy: bool,
    /// Attempt to read past LBA 0 / lead-out when `read_offset` crosses a disc edge.
    /// Falls back cleanly to silence if the drive rejects out-of-range reads.
    pub overread: bool,
    /// Track numbers to rip. Empty rips all audio tracks (`1..=N`). Include `0` to rip HTOA.
    pub tracks: Vec<u8>,
}

impl Default for RipOptions {
    fn default() -> Self {
        Self {
            read_offset: 0,
            mode: RipMode::Secure,
            max_rereads: 16,
            use_c2: true,
            test_and_copy: false,
            overread: false,
            tracks: Vec::new(),
        }
    }
}

/// Sink that receives offset-corrected 16-bit little-endian stereo PCM bytes for each track.
pub trait TrackOutput {
    fn begin(&mut self, track: u8, samples: u64) -> Result<()>;
    fn write(&mut self, pcm: &[u8]) -> Result<()>;
    fn finish(&mut self, result: &TrackResult) -> Result<()>;
}

/// Extraction metrics and checksums for a single ripped track.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrackResult {
    pub track: u8,
    pub start_lba: u32,
    pub sectors: u32,
    pub samples: u64,
    /// Standard EAC-style IEEE CRC-32 over all PCM bytes of the track.
    pub crc32: u32,
    /// EAC-style IEEE CRC-32 skipping null (`0x0000`) 16-bit samples.
    pub crc32_no_null: u32,
    /// Test-pass CRC-32 when `test_and_copy` was enabled.
    pub test_crc32: Option<u32>,
    /// Peak amplitude in `[0.0, 1.0]`.
    pub peak: f64,
    /// AccurateRip v1 track CRC (with 5-sector skip on first/last audio tracks).
    pub accuraterip_v1: u32,
    /// AccurateRip v2 track CRC (with 5-sector skip on first/last audio tracks).
    pub accuraterip_v2: u32,
    /// Total per-sector re-reads performed during this track.
    pub rereads: u32,
    /// Number of suspect sectors recovered via re-reads.
    pub recovered_sectors: u32,
    /// Number of sectors that remained unreadable or unresolved.
    pub bad_sectors: u32,
    pub verification: TrackVerification,
    /// Extraction speed as a multiple of 1x CD audio (176,400 bytes/s).
    pub speed_x: f64,
    pub duration_secs: f64,
}

/// Summary of a completed [`rip`] invocation.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RipReport {
    pub drive_vendor: String,
    pub drive_model: String,
    pub read_offset: i32,
    pub mode: RipMode,
    pub used_c2: bool,
    pub test_and_copy: bool,
    pub overread: bool,
    pub tracks: Vec<TrackResult>,
    pub total_rereads: u32,
    pub total_bad_sectors: u32,
    pub duration_secs: f64,
}

impl RipReport {
    /// Update each track's `verification` against an AccurateRip [`accuraterip::Response`].
    ///
    /// Tracks with unresolved `bad_sectors > 0` keep `TrackVerification::Errors`, and HTOA
    /// (track 0) is left unchanged.
    pub fn apply_accuraterip(&mut self, toc: &Toc, response: &accuraterip::Response) {
        let audio_numbers: Vec<u8> =
            disc_tracks(toc).into_iter().filter(|t| t.audio).map(|t| t.number).collect();
        for tr in &mut self.tracks {
            if tr.track == 0 || tr.bad_sectors > 0 {
                continue;
            }
            let Some(idx) = audio_numbers.iter().position(|&n| n == tr.track) else {
                continue;
            };
            if let Some(m) = response.match_track(idx, tr.accuraterip_v1, tr.accuraterip_v2) {
                tr.verification = TrackVerification::AccurateRip {
                    confidence: m.confidence,
                    version: m.version,
                };
            } else if response.pressings.iter().any(|p| p.tracks.get(idx).is_some()) {
                // Present in AccurateRip and differs from all pressings.
                tr.verification = TrackVerification::Mismatch;
            }
        }
    }
}

/// Derive the track list from a raw TOC.
///
/// Handles enhanced CDs by capping the final audio track of session 1 at
/// `toc.first_session_leadout`, marks data tracks with `audio = false`, and sets track 1's
/// `pregap` when track 1 starts past LBA 0.
pub fn disc_tracks(toc: &Toc) -> Vec<AudioTrack> {
    let mut entries = toc.entries.clone();
    entries.sort_by_key(|e| e.number);

    let mut out = Vec::with_capacity(entries.len());
    for (idx, entry) in entries.iter().enumerate() {
        let next = entries.get(idx + 1);
        let end_lba = match next {
            Some(nxt) => {
                if let Some(fs_lo) = toc.first_session_leadout
                    && entry.is_audio()
                    && entry.lba < fs_lo
                    && (nxt.lba >= fs_lo || !nxt.is_audio())
                {
                    fs_lo
                } else {
                    nxt.lba
                }
            }
            None => {
                if let Some(fs_lo) = toc.first_session_leadout
                    && entry.is_audio()
                    && entry.lba < fs_lo
                    && fs_lo <= toc.leadout
                {
                    fs_lo
                } else {
                    toc.leadout
                }
            }
        };

        let sectors = end_lba.saturating_sub(entry.lba);
        let pregap = if entry.number == 1 && entry.is_audio() && entry.lba > 0 {
            entry.lba
        } else {
            0
        };

        out.push(AudioTrack {
            number: entry.number,
            start_lba: entry.lba,
            sectors,
            pregap,
            isrc: None,
            pre_emphasis: (entry.control & 1) != 0,
            audio: entry.is_audio(),
            title: String::new(),
            artist: String::new(),
        });
    }
    out
}

#[derive(Clone, Copy)]
struct RipTarget {
    number: u8,
    start_lba: u32,
    sectors: u32,
    is_first_audio: bool,
    is_last_audio: bool,
}

/// Rip the selected tracks from `drive` into `output`, reporting progress and sector issues to
/// `sink` and honouring `cancel`.
pub fn rip(
    drive: &mut dyn CdDrive,
    toc: &Toc,
    options: &RipOptions,
    output: &mut dyn TrackOutput,
    sink: &dyn EventSink,
    cancel: &CancelToken,
) -> Result<RipReport> {
    cancel.check()?;
    let rip_started = Instant::now();

    let all_tracks = disc_tracks(toc);
    let audio_tracks: Vec<&AudioTrack> = all_tracks.iter().filter(|t| t.audio).collect();
    if audio_tracks.is_empty() {
        return Err(Error::NotFound("no audio tracks in TOC".into()));
    }

    let first_audio_num = audio_tracks.first().map(|t| t.number).unwrap_or(1);
    let last_audio_num = audio_tracks.last().map(|t| t.number).unwrap_or(1);
    let audio_end_lba = toc.first_session_leadout.unwrap_or_else(|| {
        audio_tracks
            .last()
            .map(|t| t.start_lba.saturating_add(t.sectors))
            .unwrap_or(toc.leadout)
    });

    let targets = resolve_targets(
        &all_tracks,
        options,
        first_audio_num,
        last_audio_num,
        sink,
    )?;

    let (drive_vendor, drive_model) = drive.model();
    let use_c2 = options.use_c2 && drive.supports_c2();
    if options.use_c2 && !use_c2 {
        sink.info("Drive does not support C2 pointers; falling back to multi-read verification");
    }

    let passes_per_track: u64 = if options.test_and_copy { 2 } else { 1 };
    let total_work_sectors: u64 =
        targets.iter().map(|t| u64::from(t.sectors)).sum::<u64>() * passes_per_track;

    let mut progress_tracker = ProgressTracker::new(total_work_sectors);
    let mut track_results = Vec::with_capacity(targets.len());
    let mut total_rereads = 0u32;
    let mut total_bad_sectors = 0u32;

    for target in targets {
        cancel.check()?;
        let samples = u64::from(target.sectors) * SAMPLES_PER_SECTOR as u64;

        let mut test_crc32 = None;
        let mut test_rereads = 0u32;
        let mut test_recovered = 0u32;
        let mut test_bad = 0u32;

        if options.test_and_copy {
            sink.send(Event::Step { name: format!("Testing track {}", target.number) });
            let pass = read_track_pass(
                drive,
                target,
                audio_end_lba,
                options,
                use_c2,
                None,
                sink,
                cancel,
                &mut progress_tracker,
            )?;
            test_crc32 = Some(pass.crc32);
            test_rereads = pass.rereads;
            test_recovered = pass.recovered_sectors;
            test_bad = pass.bad_sectors;

            // Defeat drive cache between the Test and Copy passes.
            if let Some(far) = cache_defeat_lba(target.start_lba as i32, audio_end_lba, 0) {
                let _ = drive.read_audio(far, 1, false);
            }
        }

        sink.send(Event::Step { name: format!("Ripping track {}", target.number) });
        output.begin(target.number, samples)?;
        let copy_started = Instant::now();
        let copy = read_track_pass(
            drive,
            target,
            audio_end_lba,
            options,
            use_c2,
            Some(output),
            sink,
            cancel,
            &mut progress_tracker,
        )?;
        let copy_secs = copy_started.elapsed().as_secs_f64();
        let copy_bytes = f64::from(target.sectors) * CD_SECTOR as f64;
        let speed_x = if copy_secs > 1e-6 {
            (copy_bytes / copy_secs) / CD_1X_BYTES_PER_SEC
        } else {
            0.0
        };

        let rereads = test_rereads.saturating_add(copy.rereads);
        let recovered_sectors = test_recovered.saturating_add(copy.recovered_sectors);
        let bad_sectors = test_bad.max(copy.bad_sectors);

        let verification = if bad_sectors > 0 {
            TrackVerification::Errors { sectors: bad_sectors }
        } else if let Some(t_crc) = test_crc32 {
            if t_crc == copy.crc32 {
                TrackVerification::TestAndCopy
            } else {
                sink.warn(&format!(
                    "Track {} Test & Copy CRC mismatch: test {:08X} != copy {:08X}",
                    target.number, t_crc, copy.crc32
                ));
                TrackVerification::Mismatch
            }
        } else {
            TrackVerification::ReadOnce
        };

        let result = TrackResult {
            track: target.number,
            start_lba: target.start_lba,
            sectors: target.sectors,
            samples,
            crc32: copy.crc32,
            crc32_no_null: copy.crc32_no_null,
            test_crc32,
            peak: copy.peak,
            accuraterip_v1: copy.ar_v1,
            accuraterip_v2: copy.ar_v2,
            rereads,
            recovered_sectors,
            bad_sectors,
            verification: verification.clone(),
            speed_x,
            duration_secs: copy_secs,
        };

        total_rereads = total_rereads.saturating_add(rereads);
        total_bad_sectors = total_bad_sectors.saturating_add(bad_sectors);

        output.finish(&result)?;
        sink.send(Event::TrackVerified { track: target.number, status: verification });
        track_results.push(result);
    }

    progress_tracker.emit_final(sink);

    Ok(RipReport {
        drive_vendor,
        drive_model,
        read_offset: options.read_offset,
        mode: options.mode,
        used_c2: use_c2,
        test_and_copy: options.test_and_copy,
        overread: options.overread,
        tracks: track_results,
        total_rereads,
        total_bad_sectors,
        duration_secs: rip_started.elapsed().as_secs_f64(),
    })
}

fn resolve_targets(
    all_tracks: &[AudioTrack],
    options: &RipOptions,
    first_audio_num: u8,
    last_audio_num: u8,
    sink: &dyn EventSink,
) -> Result<Vec<RipTarget>> {
    let mut targets = Vec::new();
    if options.tracks.is_empty() {
        for t in all_tracks {
            if !t.audio {
                sink.info(&format!("Skipping data track {}", t.number));
                continue;
            }
            targets.push(RipTarget {
                number: t.number,
                start_lba: t.start_lba,
                sectors: t.sectors,
                is_first_audio: t.number == first_audio_num,
                is_last_audio: t.number == last_audio_num,
            });
        }
        return Ok(targets);
    }

    for &req in &options.tracks {
        if req == 0 {
            let t1 = all_tracks.iter().find(|t| t.number == 1 && t.audio);
            match t1 {
                Some(t) if t.start_lba > 0 => {
                    targets.push(RipTarget {
                        number: 0,
                        start_lba: 0,
                        sectors: t.start_lba,
                        is_first_audio: false,
                        is_last_audio: false,
                    });
                }
                _ => {
                    return Err(Error::NotFound("no HTOA pregap before track 1".into()));
                }
            }
            continue;
        }
        let Some(track) = all_tracks.iter().find(|t| t.number == req) else {
            return Err(Error::NotFound(format!("track {req}")));
        };
        if !track.audio {
            sink.warn(&format!("Skipping data track {req}"));
            continue;
        }
        targets.push(RipTarget {
            number: track.number,
            start_lba: track.start_lba,
            sectors: track.sectors,
            is_first_audio: track.number == first_audio_num,
            is_last_audio: track.number == last_audio_num,
        });
    }
    Ok(targets)
}

struct PassOutcome {
    crc32: u32,
    crc32_no_null: u32,
    peak: f64,
    ar_v1: u32,
    ar_v2: u32,
    rereads: u32,
    recovered_sectors: u32,
    bad_sectors: u32,
}

#[allow(clippy::too_many_arguments)]
fn read_track_pass(
    drive: &mut dyn CdDrive,
    target: RipTarget,
    audio_end_lba: u32,
    options: &RipOptions,
    use_c2: bool,
    mut output: Option<&mut dyn TrackOutput>,
    sink: &dyn EventSink,
    cancel: &CancelToken,
    progress: &mut ProgressTracker,
) -> Result<PassOutcome> {
    if target.sectors == 0 {
        return Ok(PassOutcome {
            crc32: Crc32::new().finalize(),
            crc32_no_null: Crc32NoNull::new().finalize(),
            peak: 0.0,
            ar_v1: 0,
            ar_v2: 0,
            rereads: 0,
            recovered_sectors: 0,
            bad_sectors: 0,
        });
    }

    let samples_per_sector = SAMPLES_PER_SECTOR as i64;
    let total_samples = u64::from(target.sectors) * SAMPLES_PER_SECTOR as u64;
    let s_start = i64::from(target.start_lba) * samples_per_sector;
    let s_end = s_start + total_samples as i64;
    let r_start = s_start + i64::from(options.read_offset);
    let r_end = s_end + i64::from(options.read_offset);

    let raw_first = r_start.div_euclid(samples_per_sector) as i32;
    let raw_last_excl = (r_end - 1).div_euclid(samples_per_sector) as i32 + 1;
    let trim_start_bytes = (r_start.rem_euclid(samples_per_sector) as usize) * BYTES_PER_SAMPLE;
    let total_out_bytes = (target.sectors as usize) * CD_SECTOR;

    let mut emitter = TrackEmitter::new(
        trim_start_bytes,
        total_out_bytes,
        total_samples,
        target.is_first_audio,
        target.is_last_audio,
    );

    let mut overlap = OverlapTail::default();
    let mut rereads = 0u32;
    let mut recovered_sectors = 0u32;
    let mut bad_sectors = 0u32;
    let mut warned_overread = false;

    let mut presence = Presence::default();
    let audio_end = audio_end_lba as i32;
    let mut cur_lba = raw_first;

    while cur_lba < raw_last_excl {
        cancel.check()?;

        // Out-of-bounds disc edges (lead-in < 0 or lead-out >= audio_end).
        if cur_lba < 0 || cur_lba >= audio_end {
            let sector = read_edge_sector(
                drive,
                cur_lba,
                options.overread,
                use_c2,
                &mut warned_overread,
                sink,
            );
            emitter.push_sector(&sector, &mut output)?;
            // Reset overlap across synthesized silence edges so we don't match silence falsely.
            overlap.clear();
            cur_lba += 1;
            continue;
        }

        // In-bounds audio region: clamp chunk to [cur_lba .. min(raw_last_excl, audio_end)].
        let in_bounds_end = raw_last_excl.min(audio_end);
        let chunk_len = ((in_bounds_end - cur_lba) as u32).min(BLOCK_SECTORS);

        match options.mode {
            RipMode::Fast => {
                let mut block_buf: Option<Vec<u8>> = None;
                if let Ok(audio) = drive.read_audio(cur_lba, chunk_len, false)
                    && audio.pcm.len() >= chunk_len as usize * CD_SECTOR
                {
                    block_buf = Some(audio.pcm);
                    presence.saw(cur_lba as u64);
                } else {
                    still_there(drive, &presence, cur_lba)?;
                }
                let bad_before = bad_sectors;

                for i in 0..chunk_len {
                    cancel.check()?;
                    let lba = cur_lba + i as i32;
                    let sector = if let Some(ref pcm) = block_buf {
                        let off = i as usize * CD_SECTOR;
                        let mut s = [0u8; CD_SECTOR];
                        s.copy_from_slice(&pcm[off..off + CD_SECTOR]);
                        s
                    } else {
                        match drive.read_audio(lba, 1, false) {
                            Ok(a) if a.pcm.len() >= CD_SECTOR => {
                                let mut s = [0u8; CD_SECTOR];
                                s.copy_from_slice(&a.pcm[..CD_SECTOR]);
                                s
                            }
                            _ => {
                                bad_sectors += 1;
                                sink.send(Event::SectorIssue {
                                    lba: lba as u64,
                                    count: 1,
                                    recovered: false,
                                });
                                [0u8; CD_SECTOR]
                            }
                        }
                    };
                    emitter.push_sector(&sector, &mut output)?;
                    progress.advance(1, Some(lba as u64), sink);
                }
                if bad_sectors > bad_before {
                    still_there(drive, &presence, cur_lba)?;
                }
                cur_lba += chunk_len as i32;
            }
            RipMode::Secure | RipMode::Paranoid => {
                let need_dual_pass = options.mode == RipMode::Paranoid || !use_c2;

                let pass1 = read_aligned_block(
                    drive,
                    cur_lba,
                    chunk_len,
                    audio_end,
                    &overlap,
                    use_c2,
                );

                let pass2 = if need_dual_pass {
                    if let Some(far) = cache_defeat_lba(cur_lba, audio_end_lba, 0) {
                        let _ = drive.read_audio(far, 1, false);
                    }
                    Some(read_aligned_block(
                        drive,
                        cur_lba,
                        chunk_len,
                        audio_end,
                        &overlap,
                        use_c2,
                    ))
                } else {
                    None
                };
                if pass1.is_some() || matches!(pass2, Some(Some(_))) {
                    presence.saw(cur_lba as u64);
                } else {
                    still_there(drive, &presence, cur_lba)?;
                }
                let bad_before = bad_sectors;

                for i in 0..chunk_len {
                    cancel.check()?;
                    let lba = cur_lba + i as i32;
                    let idx = i as usize;

                    let s1 = pass1.as_ref().and_then(|b| b.sector(idx));
                    let s2 = pass2.as_ref().and_then(|b| b.as_ref().and_then(|x| x.sector(idx)));

                    let accepted = if !need_dual_pass {
                        // Secure + C2: clean C2 and aligned overlap accepts immediately.
                        s1.as_ref().filter(|s| s.c2_clean).map(|s| s.pcm)
                    } else {
                        // Secure without C2, or Paranoid: both passes must align, agree, and
                        // have clean C2 (when C2 is active).
                        match (&s1, &s2) {
                            (Some(a), Some(b))
                                if a.pcm == b.pcm && (!use_c2 || (a.c2_clean && b.c2_clean)) =>
                            {
                                Some(a.pcm)
                            }
                            _ => None,
                        }
                    };

                    let final_sector = if let Some(pcm) = accepted {
                        pcm
                    } else {
                        let mut seeds = Vec::new();
                        if let Some(a) = s1 {
                            seeds.push(a);
                        }
                        if let Some(b) = s2 {
                            seeds.push(b);
                        }
                        let recovery = recover_sector(
                            drive,
                            lba,
                            audio_end_lba,
                            &overlap,
                            use_c2,
                            options.mode,
                            options.max_rereads,
                            seeds,
                            cancel,
                        )?;
                        rereads = rereads.saturating_add(recovery.rereads);
                        if recovery.recovered {
                            recovered_sectors += 1;
                        } else {
                            bad_sectors += 1;
                        }
                        sink.send(Event::SectorIssue {
                            lba: lba as u64,
                            count: 1,
                            recovered: recovery.recovered,
                        });
                        recovery.pcm
                    };

                    overlap.push(lba, final_sector);
                    emitter.push_sector(&final_sector, &mut output)?;
                    progress.advance(1, Some(lba as u64), sink);
                }
                // It may also have come out in the middle of these.
                if bad_sectors > bad_before {
                    still_there(drive, &presence, cur_lba)?;
                }

                cur_lba += chunk_len as i32;
            }
        }
    }

    let (crc32, crc32_no_null, peak, ar_v1, ar_v2) = emitter.finish();
    Ok(PassOutcome {
        crc32,
        crc32_no_null,
        peak,
        ar_v1,
        ar_v2,
        rereads,
        recovered_sectors,
        bad_sectors,
    })
}

fn read_edge_sector(
    drive: &mut dyn CdDrive,
    lba: i32,
    overread: bool,
    use_c2: bool,
    warned: &mut bool,
    sink: &dyn EventSink,
) -> [u8; CD_SECTOR] {
    if !overread {
        return [0u8; CD_SECTOR];
    }
    match drive.read_audio(lba, 1, use_c2) {
        Ok(audio) if audio.pcm.len() >= CD_SECTOR => {
            let mut sector = [0u8; CD_SECTOR];
            sector.copy_from_slice(&audio.pcm[..CD_SECTOR]);
            sector
        }
        _ => {
            if !*warned {
                *warned = true;
                sink.warn(&format!(
                    "Drive could not overread at LBA {lba}; padding disc edge with silence"
                ));
            }
            [0u8; CD_SECTOR]
        }
    }
}

/// Whether the disc is still there, after a stretch of which nothing could be read.
fn still_there(drive: &mut dyn CdDrive, presence: &Presence, lba: i32) -> Result<()> {
    if let Err(Error::NoDisc) = drive.read_audio(lba, 1, false) {
        return Err(Error::NoDisc);
    }
    presence.check(|known| drive.read_audio(known as i32, 1, false).map(|_| ()))
}

/// Keeps the last 2 contiguous accepted sectors for overlap comparison and jitter alignment.
#[derive(Default)]
struct OverlapTail {
    next_lba: i32,
    sectors: Vec<[u8; CD_SECTOR]>,
}

impl OverlapTail {
    fn clear(&mut self) {
        self.sectors.clear();
    }

    fn push(&mut self, lba: i32, sector: [u8; CD_SECTOR]) {
        if self.sectors.is_empty() || lba != self.next_lba {
            self.sectors.clear();
            self.sectors.push(sector);
        } else {
            if self.sectors.len() == OVERLAP_SECTORS as usize {
                self.sectors.remove(0);
            }
            self.sectors.push(sector);
        }
        self.next_lba = lba + 1;
    }

    fn available_for(&self, cur_lba: i32) -> usize {
        if self.sectors.is_empty() || self.next_lba != cur_lba {
            return 0;
        }
        let max_before = cur_lba.max(0) as usize;
        self.sectors.len().min(max_before)
    }

    fn last_sector(&self) -> Option<&[u8; CD_SECTOR]> {
        self.sectors.last()
    }
}

#[derive(Clone)]
struct SectorSample {
    pcm: [u8; CD_SECTOR],
    c2_bits: Option<[u8; C2_BYTES]>,
    c2_clean: bool,
}

struct AlignedBlock {
    pcm: Vec<u8>,
    c2: Option<Vec<u8>>,
    /// Byte offset inside `pcm` where sector 0 of the requested chunk begins.
    start_byte: usize,
    /// Number of complete aligned sectors available starting at `start_byte`.
    sector_count: usize,
}

impl AlignedBlock {
    fn sector(&self, idx: usize) -> Option<SectorSample> {
        if idx >= self.sector_count {
            return None;
        }
        let byte_off = self.start_byte + idx * CD_SECTOR;
        let slice = self.pcm.get(byte_off..byte_off + CD_SECTOR)?;
        let mut pcm = [0u8; CD_SECTOR];
        pcm.copy_from_slice(slice);

        let (c2_bits, c2_clean) = match &self.c2 {
            Some(c2) => {
                let bits = extract_c2_sector(c2, byte_off);
                let clean = bits.iter().all(|&b| b == 0);
                (Some(bits), clean)
            }
            None => (None, true),
        };
        Some(SectorSample { pcm, c2_bits, c2_clean })
    }
}

/// Read `chunk_len` sectors starting at `cur_lba` (with overlap and trailing guard sector when
/// available) and align against `overlap` to compensate for drive jitter.
fn read_aligned_block(
    drive: &mut dyn CdDrive,
    cur_lba: i32,
    chunk_len: u32,
    audio_end: i32,
    overlap: &OverlapTail,
    use_c2: bool,
) -> Option<AlignedBlock> {
    let ov = overlap.available_for(cur_lba) as u32;
    let read_start = cur_lba - ov as i32;
    // Read one extra trailing guard sector when in bounds so positive jitter up to +588 samples
    // still yields all `chunk_len` full aligned sectors.
    let guard = if ov > 0 && cur_lba + (chunk_len as i32) < audio_end { 1 } else { 0 };
    let read_count = ov + chunk_len + guard;

    let audio: CdAudio = drive.read_audio(read_start, read_count, use_c2).ok()?;
    let expected_bytes = read_count as usize * CD_SECTOR;
    if audio.pcm.len() < expected_bytes {
        return None;
    }

    let c2 = audio.c2.filter(|c| c.len() >= read_count as usize * C2_BYTES);

    let start_byte = if ov == 0 {
        0usize
    } else {
        let ref_sector = overlap.last_sector()?;
        align_overlap(&audio.pcm, ov as usize, ref_sector)?
    };

    let avail = audio.pcm.len().saturating_sub(start_byte) / CD_SECTOR;
    Some(AlignedBlock {
        pcm: audio.pcm,
        c2,
        start_byte,
        sector_count: avail.min(chunk_len as usize),
    })
}

/// Find the byte offset in `pcm` where the first new sector after `ov` overlap sectors begins.
///
/// Checks zero jitter first; if that fails, searches outward by stereo sample shifts up to
/// `+/- MAX_JITTER_SAMPLES` (or half a sector when only 1 overlap sector is present).
fn align_overlap(pcm: &[u8], ov: usize, ref_sector: &[u8; CD_SECTOR]) -> Option<usize> {
    let expected_ref_pos = (ov - 1) * CD_SECTOR;
    let nominal_start = ov * CD_SECTOR;

    // Fast path: zero jitter.
    if pcm.get(expected_ref_pos..expected_ref_pos + CD_SECTOR) == Some(ref_sector.as_slice()) {
        return Some(nominal_start);
    }

    if ov >= 2 {
        // Avoid aligning onto a uniform/silent reference sector, where any shift could match.
        if is_uniform(ref_sector) {
            return None;
        }
        for step in 1..=MAX_JITTER_SAMPLES {
            for delta in [step, -step] {
                let byte_shift = isize::try_from(delta).ok()? * BYTES_PER_SAMPLE as isize;
                let ref_pos = expected_ref_pos as isize + byte_shift;
                let new_start = nominal_start as isize + byte_shift;
                if ref_pos < 0 || new_start < 0 {
                    continue;
                }
                let ref_pos = ref_pos as usize;
                let new_start = new_start as usize;
                if pcm.get(ref_pos..ref_pos + CD_SECTOR) == Some(ref_sector.as_slice())
                    && new_start + CD_SECTOR <= pcm.len()
                {
                    return Some(new_start);
                }
            }
        }
        None
    } else {
        // Single overlap sector: match the trailing half-sector (294 stereo samples = 1176 bytes).
        const HALF_SECTOR: usize = CD_SECTOR / 2;
        const HALF_SAMPLES: i32 = (SAMPLES_PER_SECTOR / 2) as i32;
        let ref_half = &ref_sector[HALF_SECTOR..CD_SECTOR];
        if is_uniform(ref_half) {
            return None;
        }
        let expected_half_pos = HALF_SECTOR;
        for step in 1..=HALF_SAMPLES {
            for delta in [step, -step] {
                let byte_shift = isize::try_from(delta).ok()? * BYTES_PER_SAMPLE as isize;
                let half_pos = expected_half_pos as isize + byte_shift;
                let new_start = nominal_start as isize + byte_shift;
                if half_pos < 0 || new_start < 0 {
                    continue;
                }
                let half_pos = half_pos as usize;
                let new_start = new_start as usize;
                if pcm.get(half_pos..half_pos + HALF_SECTOR) == Some(ref_half)
                    && new_start + CD_SECTOR <= pcm.len()
                {
                    return Some(new_start);
                }
            }
        }
        None
    }
}

fn is_uniform(slice: &[u8]) -> bool {
    match slice.first() {
        Some(&first) => slice.iter().all(|&b| b == first),
        None => true,
    }
}

fn extract_c2_sector(c2: &[u8], pcm_byte_offset: usize) -> [u8; C2_BYTES] {
    let mut out = [0u8; C2_BYTES];
    if pcm_byte_offset.is_multiple_of(8) {
        let start = pcm_byte_offset / 8;
        if let Some(src) = c2.get(start..start + C2_BYTES) {
            out.copy_from_slice(src);
            return out;
        }
    }
    // Unaligned bit shift (e.g., odd stereo sample jitter = 4-byte / 4-bit shift in C2 buffer).
    for byte_i in 0..CD_SECTOR {
        let src_bit_idx = pcm_byte_offset + byte_i;
        let src_byte = src_bit_idx / 8;
        let src_mask = 0x80u8 >> (src_bit_idx % 8);
        if c2.get(src_byte).is_some_and(|&v| v & src_mask != 0) {
            out[byte_i / 8] |= 0x80u8 >> (byte_i % 8);
        }
    }
    out
}

/// Pick a valid audio LBA far from `target_lba` to flush the drive's read-ahead cache.
fn cache_defeat_lba(target_lba: i32, audio_end_lba: u32, attempt: u32) -> Option<i32> {
    if audio_end_lba <= 1 {
        return None;
    }
    let end = audio_end_lba as i32;
    let target = target_lba.clamp(0, end - 1);
    let half = (end / 2).max(1);
    let spread = (attempt as i32 % 16).min(end - 1);
    let candidate = (target + half + spread) % end;
    if candidate == target {
        Some((target + 1) % end)
    } else {
        Some(candidate)
    }
}

struct RecoveryOutcome {
    pcm: [u8; CD_SECTOR],
    rereads: u32,
    recovered: bool,
}

struct VoteBucket {
    pcm: [u8; CD_SECTOR],
    total: u32,
    clean_c2: u32,
}

#[allow(clippy::too_many_arguments)]
fn recover_sector(
    drive: &mut dyn CdDrive,
    lba: i32,
    audio_end_lba: u32,
    overlap: &OverlapTail,
    use_c2: bool,
    mode: RipMode,
    max_rereads: u32,
    seeds: Vec<SectorSample>,
    cancel: &CancelToken,
) -> Result<RecoveryOutcome> {
    let mut buckets: Vec<VoteBucket> = Vec::new();
    let mut all_reads: Vec<SectorSample> = Vec::new();

    for sample in seeds {
        record_vote(&mut buckets, &sample);
        all_reads.push(sample);
    }

    let mut rereads = 0u32;
    for attempt in 0..max_rereads {
        cancel.check()?;
        if let Some(far) = cache_defeat_lba(lba, audio_end_lba, attempt + 1) {
            let _ = drive.read_audio(far, 1, false);
        }
        rereads += 1;

        // Try an overlapped read first so jitter during re-reads is also compensated; fall back to
        // a direct single-sector read if overlap cannot align.
        let sample = read_aligned_block(drive, lba, 1, audio_end_lba as i32, overlap, use_c2)
            .and_then(|b| b.sector(0))
            .or_else(|| read_single_sector_direct(drive, lba, use_c2));

        if let Some(s) = sample {
            record_vote(&mut buckets, &s);
            all_reads.push(s);
            if let Some(winner) = check_consensus(&buckets, use_c2, mode) {
                return Ok(RecoveryOutcome { pcm: winner, rereads, recovered: true });
            }
        }
    }

    // Re-read budget exhausted without consensus: synthesize best-effort sector bytes.
    let pcm = if all_reads.is_empty() {
        [0u8; CD_SECTOR]
    } else {
        reconstruct_best_effort(&all_reads)
    };
    Ok(RecoveryOutcome { pcm, rereads, recovered: false })
}

fn read_single_sector_direct(drive: &mut dyn CdDrive, lba: i32, use_c2: bool) -> Option<SectorSample> {
    let audio = drive.read_audio(lba, 1, use_c2).ok()?;
    if audio.pcm.len() < CD_SECTOR {
        return None;
    }
    let mut pcm = [0u8; CD_SECTOR];
    pcm.copy_from_slice(&audio.pcm[..CD_SECTOR]);
    let (c2_bits, c2_clean) = match audio.c2 {
        Some(c2) if c2.len() >= C2_BYTES => {
            let mut bits = [0u8; C2_BYTES];
            bits.copy_from_slice(&c2[..C2_BYTES]);
            let clean = bits.iter().all(|&b| b == 0);
            (Some(bits), clean)
        }
        _ => (None, !use_c2),
    };
    Some(SectorSample { pcm, c2_bits, c2_clean })
}

fn record_vote(buckets: &mut Vec<VoteBucket>, sample: &SectorSample) {
    if let Some(bucket) = buckets.iter_mut().find(|b| b.pcm == sample.pcm) {
        bucket.total += 1;
        if sample.c2_clean {
            bucket.clean_c2 += 1;
        }
    } else {
        buckets.push(VoteBucket {
            pcm: sample.pcm,
            total: 1,
            clean_c2: u32::from(sample.c2_clean),
        });
    }
}

fn check_consensus(buckets: &[VoteBucket], use_c2: bool, mode: RipMode) -> Option<[u8; CD_SECTOR]> {
    if buckets.is_empty() {
        return None;
    }
    let (req_clean, req_total) = match mode {
        RipMode::Paranoid => (3u32, 4u32),
        RipMode::Secure | RipMode::Fast => (2u32, 3u32),
    };

    if use_c2 {
        // Prefer clean-C2 consensus first.
        let mut best_clean = (0usize, 0u32);
        let mut second_clean = 0u32;
        for (i, b) in buckets.iter().enumerate() {
            if b.clean_c2 > best_clean.1 {
                second_clean = best_clean.1;
                best_clean = (i, b.clean_c2);
            } else if b.clean_c2 > second_clean {
                second_clean = b.clean_c2;
            }
        }
        if best_clean.1 >= req_clean && best_clean.1 > second_clean {
            return Some(buckets[best_clean.0].pcm);
        }
    }

    let mut best = (0usize, 0u32);
    let mut second = 0u32;
    for (i, b) in buckets.iter().enumerate() {
        if b.total > best.1 {
            second = best.1;
            best = (i, b.total);
        } else if b.total > second {
            second = b.total;
        }
    }
    if best.1 >= req_total && best.1 > second {
        return Some(buckets[best.0].pcm);
    }
    if !use_c2 && best.1 >= req_clean && best.1 >= second + 2 {
        return Some(buckets[best.0].pcm);
    }
    None
}

/// Per-byte fallback reconstruction for unresolved sectors: prefer C2-clean bytes, then majority.
fn reconstruct_best_effort(reads: &[SectorSample]) -> [u8; CD_SECTOR] {
    let mut out = [0u8; CD_SECTOR];
    for (byte_idx, dst) in out.iter_mut().enumerate() {
        let mask = 0x80u8 >> (byte_idx % 8);
        let c2_byte = byte_idx / 8;

        // First collect votes from reads whose C2 bit is clean at this byte; fall back to all reads.
        let mut counts = [0u16; 256];
        let mut clean_any = false;
        for r in reads {
            let clean = r.c2_bits.as_ref().is_none_or(|bits| bits[c2_byte] & mask == 0);
            if clean {
                counts[usize::from(r.pcm[byte_idx])] += 1;
                clean_any = true;
            }
        }
        if !clean_any {
            for r in reads {
                counts[usize::from(r.pcm[byte_idx])] += 1;
            }
        }

        let mut best_val = 0u8;
        let mut best_cnt = 0u16;
        for (val, &cnt) in counts.iter().enumerate() {
            if cnt > best_cnt {
                best_cnt = cnt;
                best_val = val as u8;
            }
        }
        *dst = best_val;
    }
    out
}

/// Streams offset-trimmed PCM slices to `TrackOutput` while computing CRCs and peak amplitude.
struct TrackEmitter {
    skip_remaining: usize,
    emit_remaining: usize,
    crc32: Crc32,
    crc32_no_null: Crc32NoNull,
    ar: accuraterip::CrcCalculator,
    max_abs: i32,
}

impl TrackEmitter {
    fn new(
        trim_start_bytes: usize,
        total_out_bytes: usize,
        total_samples: u64,
        is_first_audio: bool,
        is_last_audio: bool,
    ) -> Self {
        Self {
            skip_remaining: trim_start_bytes,
            emit_remaining: total_out_bytes,
            crc32: Crc32::new(),
            crc32_no_null: Crc32NoNull::new(),
            ar: accuraterip::CrcCalculator::new(total_samples, is_first_audio, is_last_audio),
            max_abs: 0,
        }
    }

    fn push_sector(
        &mut self,
        sector: &[u8; CD_SECTOR],
        output: &mut Option<&mut dyn TrackOutput>,
    ) -> Result<()> {
        if self.emit_remaining == 0 {
            return Ok(());
        }
        let mut slice: &[u8] = sector;
        if self.skip_remaining > 0 {
            let skip = self.skip_remaining.min(slice.len());
            self.skip_remaining -= skip;
            slice = &slice[skip..];
        }
        if slice.is_empty() {
            return Ok(());
        }
        let take = self.emit_remaining.min(slice.len());
        let valid = &slice[..take];
        self.emit_remaining -= take;

        self.crc32.update(valid);
        self.crc32_no_null.update(valid);
        self.ar.update(valid);
        for sample in valid.as_chunks::<2>().0 {
            let v = i32::from(i16::from_le_bytes(*sample)).abs();
            if v > self.max_abs {
                self.max_abs = v;
            }
        }

        if let Some(out) = output.as_deref_mut() {
            out.write(valid)?;
        }
        Ok(())
    }

    fn finish(self) -> (u32, u32, f64, u32, u32) {
        let (ar_v1, ar_v2) = self.ar.finish();
        let peak = f64::from(self.max_abs) / 32768.0;
        (self.crc32.finalize(), self.crc32_no_null.finalize(), peak, ar_v1, ar_v2)
    }
}

struct ProgressTracker {
    done: u64,
    last_done: u64,
    total: u64,
    last_sample: Instant,
    last_emit: Option<Instant>,
    speed: SpeedEma,
    last_lba: Option<u64>,
}

impl ProgressTracker {
    fn new(total: u64) -> Self {
        Self {
            done: 0,
            last_done: 0,
            total,
            last_sample: Instant::now(),
            last_emit: None,
            speed: SpeedEma::default(),
            last_lba: None,
        }
    }

    fn advance(&mut self, sectors: u64, lba: Option<u64>, sink: &dyn EventSink) {
        self.done = self.done.saturating_add(sectors).min(self.total);
        self.last_lba = lba;
        let now = Instant::now();
        let should_emit = self
            .last_emit
            .is_none_or(|prev| now.duration_since(prev) >= PROGRESS_INTERVAL);
        if should_emit {
            self.last_emit = Some(now);
            self.emit(now, sink);
        }
    }

    fn emit_final(&mut self, sink: &dyn EventSink) {
        self.done = self.total;
        self.emit(Instant::now(), sink);
    }

    fn emit(&mut self, now: Instant, sink: &dyn EventSink) {
        let dt = now.saturating_duration_since(self.last_sample);
        let delta_bytes = self.done.saturating_sub(self.last_done).saturating_mul(CD_SECTOR as u64);
        let bps = self.speed.update(delta_bytes, dt);
        self.last_done = self.done;
        self.last_sample = now;
        sink.send(Event::Progress(Progress {
            done: self.done,
            total: self.total,
            bytes_per_second: bps,
            lba: self.last_lba,
        }));
    }
}
