use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use mrr_cdda::{
    BYTES_PER_SAMPLE, RipMode, RipOptions, SAMPLES_PER_SECTOR, TrackOutput, TrackResult,
    accuraterip, disc_tracks, gaps, log, rip,
};
use mrr_core::{
    C2_BYTES, CD_SECTOR, CancelToken, CdAudio, CdDrive, Error, Event, EventSink, Result, Toc,
    TocEntry, TrackVerification,
};

/// Build deterministic non-uniform PCM audio for a synthetic disc of `total_sectors` sectors,
/// plus optional lead-in and lead-out audio for overread tests.
fn make_disc_audio(sectors: usize, seed: u32) -> Vec<u8> {
    let mut buf = vec![0u8; sectors * CD_SECTOR];
    for (i, chunk) in buf.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let x = (i as u32)
            .wrapping_mul(0x9E37_79B1)
            .wrapping_add(seed)
            .rotate_left((i % 19) as u32);
        let l = (x & 0x7FFF) as i16 - 16384;
        let r = ((x >> 16) & 0x7FFF) as i16 - 16384;
        chunk[0..2].copy_from_slice(&l.to_le_bytes());
        chunk[2..4].copy_from_slice(&r.to_le_bytes());
    }
    buf
}

#[derive(Clone)]
enum Fault {
    /// Corrupt `count` reads of this LBA with C2 bit set, then read cleanly.
    TransientC2 { remaining: u32, xor_byte: usize },
    /// Corrupt `count` reads of this LBA silently (no C2 flag), then read cleanly.
    TransientSilent { remaining: u32, xor_byte: usize },
    /// Fail `count` reads with `Error::BadSector`, then read cleanly.
    TransientIoError { remaining: u32 },
    /// Always fail with `Error::BadSector`.
    PermanentIoError,
    /// Always return changing garbage bytes with C2 flag set.
    PermanentRandomC2 { counter: u32 },
}

/// Synthetic `CdDrive` with configurable hardware read offset, overread support, C2 support,
/// block jitter, drive cache simulation, and per-LBA fault injection.
struct FakeCdDrive {
    vendor: String,
    model: String,
    toc: Toc,
    /// True disc audio starting at LBA 0 (`0..audio_end_lba`).
    disc_pcm: Vec<u8>,
    /// Optional lead-in audio for negative LBAs (`-leadin_sectors..0`).
    leadin_pcm: Vec<u8>,
    /// Optional lead-out audio past `disc_pcm`.
    leadout_pcm: Vec<u8>,
    /// Hardware read offset correction (same convention as EAC / AccurateRip: a drive with
    /// `+O` correction returns true disc sample `s` when reading raw sample `s + O`, i.e., raw
    /// stream index `r` contains true disc sample `r - O`).
    hw_offset: i32,
    allow_overread: bool,
    c2_supported: bool,
    /// Per-read jitter schedule (in stereo samples) applied to sequential block reads after the first.
    jitter_schedule: Vec<i32>,
    read_calls: usize,
    /// Simulated single-LBA read cache: a re-read of the same LBA without an intervening far read
    /// returns the cached (corrupted) data!
    simulate_cache: bool,
    last_read_lba: Option<i32>,
    cached_last: Option<(Vec<u8>, Option<Vec<u8>>)>,
    faults: HashMap<i32, Fault>,
    /// From this read on there is no disc; the error says so, or only that the drive does not answer.
    out_after: Option<(usize, bool)>,
}

impl FakeCdDrive {
    fn new(toc: Toc, disc_pcm: Vec<u8>) -> Self {
        Self {
            vendor: "FAKE".into(),
            model: "DRIVE-1000".into(),
            toc,
            disc_pcm,
            leadin_pcm: Vec::new(),
            leadout_pcm: Vec::new(),
            hw_offset: 0,
            allow_overread: false,
            c2_supported: true,
            jitter_schedule: Vec::new(),
            read_calls: 0,
            simulate_cache: false,
            last_read_lba: None,
            cached_last: None,
            faults: HashMap::new(),
            out_after: None,
        }
    }

    fn audio_sectors(&self) -> i32 {
        (self.disc_pcm.len() / CD_SECTOR) as i32
    }

    /// Return true disc stereo sample `s` (where LBA 0 sample 0 is `s = 0`).
    fn sample_at_disc(&self, s: i64) -> [u8; 4] {
        let total_disc_samples = (self.disc_pcm.len() / BYTES_PER_SAMPLE) as i64;
        if s >= 0 && s < total_disc_samples {
            let b = s as usize * 4;
            return [self.disc_pcm[b], self.disc_pcm[b + 1], self.disc_pcm[b + 2], self.disc_pcm[b + 3]];
        }
        if s < 0 {
            let leadin_samples = (self.leadin_pcm.len() / BYTES_PER_SAMPLE) as i64;
            let idx = leadin_samples + s;
            if idx >= 0 && idx < leadin_samples {
                let b = idx as usize * 4;
                return [
                    self.leadin_pcm[b],
                    self.leadin_pcm[b + 1],
                    self.leadin_pcm[b + 2],
                    self.leadin_pcm[b + 3],
                ];
            }
        } else {
            let leadout_samples = (self.leadout_pcm.len() / BYTES_PER_SAMPLE) as i64;
            let idx = s - total_disc_samples;
            if idx >= 0 && idx < leadout_samples {
                let b = idx as usize * 4;
                return [
                    self.leadout_pcm[b],
                    self.leadout_pcm[b + 1],
                    self.leadout_pcm[b + 2],
                    self.leadout_pcm[b + 3],
                ];
            }
        }
        [0, 0, 0, 0]
    }
}

impl CdDrive for FakeCdDrive {
    fn model(&self) -> (String, String) {
        (self.vendor.clone(), self.model.clone())
    }

    fn toc(&mut self) -> Result<Toc> {
        Ok(self.toc.clone())
    }

    fn supports_c2(&mut self) -> bool {
        self.c2_supported
    }

    fn read_audio(&mut self, lba: i32, count: u32, c2: bool) -> Result<CdAudio> {
        let call_idx = self.read_calls;
        self.read_calls += 1;
        if let Some((reads, says)) = self.out_after
            && call_idx >= reads
        {
            return Err(if says { Error::NoDisc } else { Error::Other("SG_IO host error".into()) });
        }

        let end_lba = lba + count as i32;
        if !self.allow_overread && (lba < 0 || end_lba > self.audio_sectors()) {
            return Err(Error::BadSector {
                lba: lba.max(0) as u64,
                reason: "out of range (overread not supported)".into(),
            });
        }

        // Cache simulation: if reading the exact same single LBA without an intervening far read,
        // return the stale cached result (proves cache-defeating far reads work!).
        if self.simulate_cache
            && count == 1
            && self.last_read_lba == Some(lba)
            && let Some((ref cached_pcm, ref cached_c2)) = self.cached_last
        {
            return Ok(CdAudio {
                pcm: cached_pcm.clone(),
                c2: if c2 && self.c2_supported { cached_c2.clone() } else { None },
            });
        }

        // Apply jitter schedule only to multi-sector block reads after call 0.
        let jitter_samples = if call_idx > 0 && count > 1 && !self.jitter_schedule.is_empty() {
            self.jitter_schedule[call_idx % self.jitter_schedule.len()]
        } else {
            0
        };

        let mut pcm = vec![0u8; count as usize * CD_SECTOR];
        let mut c2_buf = vec![0u8; count as usize * C2_BYTES];

        // A drive with hardware correction `hw_offset` returns true disc sample `r - hw_offset`
        // at raw sample position `r`. Jitter shifts the returned stream by `jitter_samples`.
        let base_raw_sample = i64::from(lba) * SAMPLES_PER_SECTOR as i64;
        for sample_i in 0..(count as usize * SAMPLES_PER_SECTOR) {
            let raw_sample = base_raw_sample + sample_i as i64;
            let disc_sample = raw_sample - i64::from(self.hw_offset) - i64::from(jitter_samples);
            let bytes = self.sample_at_disc(disc_sample);
            let dst = sample_i * 4;
            pcm[dst..dst + 4].copy_from_slice(&bytes);
        }

        // Apply per-LBA faults
        for i in 0..count {
            let cur = lba + i as i32;
            let Some(fault) = self.faults.get_mut(&cur) else {
                continue;
            };
            let sec_off = i as usize * CD_SECTOR;
            let c2_off = i as usize * C2_BYTES;
            match fault {
                Fault::TransientC2 { remaining, xor_byte } => {
                    if *remaining > 0 {
                        *remaining -= 1;
                        let b = *xor_byte % CD_SECTOR;
                        pcm[sec_off + b] ^= 0xA5;
                        c2_buf[c2_off + b / 8] |= 0x80 >> (b % 8);
                    }
                }
                Fault::TransientSilent { remaining, xor_byte } => {
                    if *remaining > 0 {
                        *remaining -= 1;
                        let b = *xor_byte % CD_SECTOR;
                        pcm[sec_off + b] ^= 0x5A;
                    }
                }
                Fault::TransientIoError { remaining } => {
                    if *remaining > 0 {
                        *remaining -= 1;
                        return Err(Error::BadSector {
                            lba: cur.max(0) as u64,
                            reason: "transient read error".into(),
                        });
                    }
                }
                Fault::PermanentIoError => {
                    return Err(Error::BadSector {
                        lba: cur.max(0) as u64,
                        reason: "unreadable scratch".into(),
                    });
                }
                Fault::PermanentRandomC2 { counter } => {
                    *counter = counter.wrapping_add(1);
                    let pattern = (*counter as u8).wrapping_mul(37).wrapping_add(11);
                    for byte in &mut pcm[sec_off..sec_off + CD_SECTOR] {
                        *byte ^= pattern;
                    }
                    for byte in &mut c2_buf[c2_off..c2_off + C2_BYTES] {
                        *byte = 0xFF;
                    }
                }
            }
        }

        let out_c2 = if c2 && self.c2_supported { Some(c2_buf) } else { None };
        if self.simulate_cache {
            self.last_read_lba = Some(lba);
            if count == 1 {
                self.cached_last = Some((pcm.clone(), out_c2.clone()));
            } else {
                self.cached_last = None;
            }
        }
        Ok(CdAudio { pcm, c2: out_c2 })
    }

    fn cd_text(&mut self) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }
    fn isrc(&mut self, _track: u8) -> Result<Option<String>> {
        Ok(None)
    }
    fn catalog_number(&mut self) -> Result<Option<String>> {
        Ok(None)
    }
    fn set_speed(&mut self, _speed: Option<u32>) -> Result<()> {
        Ok(())
    }
}

#[derive(Default)]
struct MemoryOutput {
    tracks: BTreeMap<u8, Vec<u8>>,
    results: Vec<TrackResult>,
    current: u8,
}

impl TrackOutput for MemoryOutput {
    fn begin(&mut self, track: u8, samples: u64) -> Result<()> {
        self.current = track;
        self.tracks.insert(track, Vec::with_capacity(samples as usize * BYTES_PER_SAMPLE));
        Ok(())
    }
    fn write(&mut self, pcm: &[u8]) -> Result<()> {
        self.tracks.get_mut(&self.current).unwrap().extend_from_slice(pcm);
        Ok(())
    }
    fn finish(&mut self, result: &TrackResult) -> Result<()> {
        self.results.push(result.clone());
        Ok(())
    }
}

#[derive(Default, Clone)]
struct EventCollector {
    events: Arc<Mutex<Vec<Event>>>,
}

impl EventSink for EventCollector {
    fn send(&self, event: Event) {
        self.events.lock().unwrap().push(event);
    }
}

#[test]
fn a_cd_that_comes_out_is_not_ripped_as_silence() {
    let toc = Toc { entries: vec![TocEntry { number: 1, control: 0, lba: 0 }], leadout: 200, first_session_leadout: None };
    for mode in [RipMode::Fast, RipMode::Secure, RipMode::Paranoid] {
        for says in [true, false] {
            // In the middle, and when only the last block is left.
            for reads in [3, if mode == RipMode::Paranoid { 21 } else { 7 }] {
                let mut drive = FakeCdDrive::new(toc.clone(), make_disc_audio(200, 7));
                drive.out_after = Some((reads, says));
                let options = RipOptions { mode, ..Default::default() };
                let mut out = MemoryOutput::default();
                let result = rip(&mut drive, &toc, &options, &mut out, &EventCollector::default(), &CancelToken::new());
                assert!(matches!(result, Err(Error::NoDisc)), "{mode:?}, {says}, {reads}: {:?}", result.map(|r| r.total_bad_sectors));
                assert!(out.results.is_empty());
            }
        }
    }
}

#[test]
fn positive_and_negative_offsets_are_bit_exact_across_track_joins_and_edges() {
    // 3 tracks: 0..40, 40..80, 80..120 (120 sectors total)
    let toc = Toc {
        entries: vec![
            TocEntry { number: 1, control: 0, lba: 0 },
            TocEntry { number: 2, control: 0, lba: 40 },
            TocEntry { number: 3, control: 0, lba: 80 },
        ],
        leadout: 120,
        first_session_leadout: None,
    };
    let true_disc = make_disc_audio(120, 0x1234);
    let leadin = make_disc_audio(3, 0xAAAA);
    let leadout = make_disc_audio(3, 0xBBBB);

    // Test positive multi-sector offset (+667) AND negative multi-sector offset (-600),
    // both with overread=false (silence at disc edges) and overread=true (100% bit-exact!).
    for &offset in &[6i32, 667, -24, -600] {
        for &overread in &[false, true] {
            let mut drive = FakeCdDrive::new(toc.clone(), true_disc.clone());
            drive.hw_offset = offset;
            drive.leadin_pcm = leadin.clone();
            drive.leadout_pcm = leadout.clone();
            drive.allow_overread = overread;

            let opts = RipOptions {
                read_offset: offset,
                mode: RipMode::Secure,
                overread,
                ..Default::default()
            };
            let mut out = MemoryOutput::default();
            let sink = EventCollector::default();
            let report = rip(&mut drive, &toc, &opts, &mut out, &sink, &CancelToken::new()).unwrap();

            assert_eq!(report.tracks.len(), 3);
            assert_eq!(report.total_bad_sectors, 0);

            // Track 2 (middle track, crossing both track 1->2 and 2->3 joins) MUST ALWAYS be
            // 100% bit-exact regardless of overread setting!
            assert_eq!(
                out.tracks[&2],
                true_disc[40 * CD_SECTOR..80 * CD_SECTOR],
                "track 2 mismatch for offset={offset}, overread={overread}"
            );

            // Concatenate all 3 ripped tracks and compare against expected disc bytes.
            let mut full = Vec::new();
            full.extend_from_slice(&out.tracks[&1]);
            full.extend_from_slice(&out.tracks[&2]);
            full.extend_from_slice(&out.tracks[&3]);
            assert_eq!(full.len(), true_disc.len());

            if overread {
                // With overread enabled and supported by drive, the entire disc is bit-exact!
                assert_eq!(full, true_disc, "overread disc mismatch for offset={offset}");
            } else if offset > 0 {
                // Positive offset without overread pads the final `offset` samples with silence.
                let pad_bytes = offset as usize * 4;
                let keep = true_disc.len() - pad_bytes;
                assert_eq!(&full[..keep], &true_disc[..keep]);
                assert!(full[keep..].iter().all(|&b| b == 0));
            } else if offset < 0 {
                // Negative offset without overread pads the first `|offset|` samples with silence.
                let pad_bytes = (-offset) as usize * 4;
                assert!(full[..pad_bytes].iter().all(|&b| b == 0));
                assert_eq!(&full[pad_bytes..], &true_disc[pad_bytes..]);
            }
        }
    }
}

#[test]
fn overread_requested_on_non_overreading_drive_falls_back_to_silence() {
    let toc = Toc {
        entries: vec![TocEntry { number: 1, control: 0, lba: 0 }],
        leadout: 20,
        first_session_leadout: None,
    };
    let true_disc = make_disc_audio(20, 0x5555);
    let mut drive = FakeCdDrive::new(toc.clone(), true_disc.clone());
    drive.hw_offset = 48;
    drive.allow_overread = false; // drive rejects lead-out read!

    let opts = RipOptions {
        read_offset: 48,
        mode: RipMode::Secure,
        overread: true,
        ..Default::default()
    };
    let mut out = MemoryOutput::default();
    let sink = EventCollector::default();
    let report = rip(&mut drive, &toc, &opts, &mut out, &sink, &CancelToken::new()).unwrap();

    assert_eq!(report.total_bad_sectors, 0);
    let pad = 48 * 4;
    let keep = true_disc.len() - pad;
    assert_eq!(&out.tracks[&1][..keep], &true_disc[..keep]);
    assert!(out.tracks[&1][keep..].iter().all(|&b| b == 0));
}

#[test]
fn secure_mode_compensates_for_drive_jitter_bit_exact() {
    let toc = Toc {
        entries: vec![TocEntry { number: 1, control: 0, lba: 0 }],
        leadout: 90,
        first_session_leadout: None,
    };
    let true_disc = make_disc_audio(90, 0x7777);
    let mut drive = FakeCdDrive::new(toc.clone(), true_disc.clone());
    // Inject +/- sample jitter on subsequent block reads!
    drive.jitter_schedule = vec![0, 17, -43, 120, -205, 5];

    let opts = RipOptions { mode: RipMode::Secure, use_c2: true, ..Default::default() };
    let mut out = MemoryOutput::default();
    let sink = EventCollector::default();
    let report = rip(&mut drive, &toc, &opts, &mut out, &sink, &CancelToken::new()).unwrap();

    assert_eq!(report.total_bad_sectors, 0);
    assert_eq!(out.tracks[&1], true_disc);
}

#[test]
fn secure_mode_recovers_c2_transient_and_silent_errors_with_cache_defeat() {
    let toc = Toc {
        entries: vec![TocEntry { number: 1, control: 0, lba: 0 }],
        leadout: 60,
        first_session_leadout: None,
    };
    let true_disc = make_disc_audio(60, 0x9999);

    // Case A: C2-flagged transient error + transient I/O error with cache simulation ON
    let mut drive = FakeCdDrive::new(toc.clone(), true_disc.clone());
    drive.simulate_cache = true;
    drive.faults.insert(10, Fault::TransientC2 { remaining: 2, xor_byte: 512 });
    drive.faults.insert(35, Fault::TransientIoError { remaining: 1 });

    let opts = RipOptions {
        mode: RipMode::Secure,
        use_c2: true,
        max_rereads: 10,
        ..Default::default()
    };
    let mut out = MemoryOutput::default();
    let sink = EventCollector::default();
    let report = rip(&mut drive, &toc, &opts, &mut out, &sink, &CancelToken::new()).unwrap();

    assert_eq!(out.tracks[&1], true_disc);
    assert_eq!(report.tracks[0].bad_sectors, 0);
    assert!(report.tracks[0].recovered_sectors >= 2);
    assert!(report.tracks[0].rereads >= 4);

    let events = sink.events.lock().unwrap();
    assert!(events.iter().any(|e| matches!(e, Event::SectorIssue { lba: 10, recovered: true, .. })));

    // Case B: Drive without C2 support + silent transient corruption -> recovered via dual pass
    let mut drive_noc2 = FakeCdDrive::new(toc.clone(), true_disc.clone());
    drive_noc2.c2_supported = false;
    drive_noc2.simulate_cache = true;
    drive_noc2.faults.insert(15, Fault::TransientSilent { remaining: 1, xor_byte: 100 });

    let mut out2 = MemoryOutput::default();
    let report2 =
        rip(&mut drive_noc2, &toc, &opts, &mut out2, &EventCollector::default(), &CancelToken::new())
            .unwrap();
    assert!(!report2.used_c2);
    assert_eq!(out2.tracks[&1], true_disc);
    assert_eq!(report2.tracks[0].bad_sectors, 0);
    assert_eq!(report2.tracks[0].recovered_sectors, 1);
}

#[test]
fn permanently_bad_sectors_are_reported_and_non_fatal() {
    let toc = Toc {
        entries: vec![TocEntry { number: 1, control: 0, lba: 0 }],
        leadout: 40,
        first_session_leadout: None,
    };
    let true_disc = make_disc_audio(40, 0xCAFE);
    let mut drive = FakeCdDrive::new(toc.clone(), true_disc.clone());
    drive.faults.insert(5, Fault::PermanentIoError);
    drive.faults.insert(30, Fault::PermanentRandomC2 { counter: 0 });

    let opts = RipOptions {
        mode: RipMode::Secure,
        use_c2: true,
        max_rereads: 4,
        ..Default::default()
    };
    let mut out = MemoryOutput::default();
    let sink = EventCollector::default();
    let report = rip(&mut drive, &toc, &opts, &mut out, &sink, &CancelToken::new()).unwrap();

    assert_eq!(report.tracks[0].bad_sectors, 2);
    assert_eq!(report.tracks[0].verification, TrackVerification::Errors { sectors: 2 });

    // Every non-bad sector MUST still be bit-exact!
    for s in 0..40 {
        if s == 5 || s == 30 {
            continue;
        }
        let range = s * CD_SECTOR..(s + 1) * CD_SECTOR;
        assert_eq!(out.tracks[&1][range.clone()], true_disc[range], "sector {s} mismatch");
    }

    let events = sink.events.lock().unwrap();
    assert!(events.iter().any(|e| matches!(e, Event::SectorIssue { lba: 5, recovered: false, .. })));
    assert!(events.iter().any(|e| matches!(e, Event::SectorIssue { lba: 30, recovered: false, .. })));
}

#[test]
fn fast_mode_reads_once_and_test_and_copy_compares_passes() {
    let toc = Toc {
        entries: vec![TocEntry { number: 1, control: 0, lba: 0 }],
        leadout: 26,
        first_session_leadout: None,
    };
    let true_disc = make_disc_audio(26, 0x3333);

    // Fast mode: 26 sectors fit in 1 block -> exactly 1 drive.read_audio call!
    let mut fast_drive = FakeCdDrive::new(toc.clone(), true_disc.clone());
    let fast_opts = RipOptions { mode: RipMode::Fast, ..Default::default() };
    let mut out = MemoryOutput::default();
    let report = rip(
        &mut fast_drive,
        &toc,
        &fast_opts,
        &mut out,
        &EventCollector::default(),
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(fast_drive.read_calls, 1);
    assert_eq!(report.tracks[0].verification, TrackVerification::ReadOnce);
    assert_eq!(out.tracks[&1], true_disc);

    // Test & Copy: matching passes -> TestAndCopy
    let mut tc_drive = FakeCdDrive::new(toc.clone(), true_disc.clone());
    let tc_opts = RipOptions {
        mode: RipMode::Fast,
        test_and_copy: true,
        ..Default::default()
    };
    let mut out_tc = MemoryOutput::default();
    let report_tc = rip(
        &mut tc_drive,
        &toc,
        &tc_opts,
        &mut out_tc,
        &EventCollector::default(),
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(report_tc.tracks[0].verification, TrackVerification::TestAndCopy);
    assert_eq!(report_tc.tracks[0].test_crc32, Some(report_tc.tracks[0].crc32));

    // Test & Copy with silent glitch on pass 1 only (in Fast mode) -> Mismatch!
    let mut bad_tc_drive = FakeCdDrive::new(toc.clone(), true_disc.clone());
    bad_tc_drive.faults.insert(10, Fault::TransientSilent { remaining: 1, xor_byte: 42 });
    let mut out_bad = MemoryOutput::default();
    let report_bad = rip(
        &mut bad_tc_drive,
        &toc,
        &tc_opts,
        &mut out_bad,
        &EventCollector::default(),
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(report_bad.tracks[0].verification, TrackVerification::Mismatch);
    assert_ne!(report_bad.tracks[0].test_crc32, Some(report_bad.tracks[0].crc32));
}

#[test]
fn enhanced_cd_skips_data_track_and_uses_first_session_leadout() {
    let toc = Toc {
        entries: vec![
            TocEntry { number: 1, control: 0, lba: 0 },
            TocEntry { number: 2, control: 0, lba: 20 },
            TocEntry { number: 3, control: 4, lba: 11_445 }, // Session 2 data track
        ],
        leadout: 20_000,
        first_session_leadout: Some(45),
    };
    let tracks = disc_tracks(&toc);
    assert_eq!(tracks.len(), 3);
    assert!(tracks[0].audio);
    assert_eq!(tracks[0].sectors, 20);
    assert!(tracks[1].audio);
    assert_eq!(tracks[1].sectors, 25); // 45 - 20 (NOT 11445 - 20!)
    assert!(!tracks[2].audio);

    let true_disc = make_disc_audio(45, 0xBEEF);
    let mut drive = FakeCdDrive::new(toc.clone(), true_disc.clone());
    let mut out = MemoryOutput::default();
    let report = rip(
        &mut drive,
        &toc,
        &RipOptions::default(),
        &mut out,
        &EventCollector::default(),
        &CancelToken::new(),
    )
    .unwrap();

    assert_eq!(report.tracks.len(), 2);
    assert_eq!(out.tracks[&1], true_disc[0..20 * CD_SECTOR]);
    assert_eq!(out.tracks[&2], true_disc[20 * CD_SECTOR..45 * CD_SECTOR]);
    assert!(!out.tracks.contains_key(&3));
}

#[test]
fn htoa_detection_and_ripping_track_zero() {
    let toc = Toc {
        entries: vec![TocEntry { number: 1, control: 0, lba: 50 }],
        leadout: 90,
        first_session_leadout: None,
    };

    // Silent pregap -> has_audio = false
    let mut silent_disc = make_disc_audio(90, 0x1010);
    silent_disc[..50 * CD_SECTOR].fill(0);
    let mut silent_drive = FakeCdDrive::new(toc.clone(), silent_disc);
    let info_silent = gaps::detect_htoa(&mut silent_drive, &toc, &CancelToken::new())
        .unwrap()
        .unwrap();
    assert_eq!(info_silent.sectors, 50);
    assert!(!info_silent.has_audio);

    // Real HTOA audio -> has_audio = true and track 0 rips bit-exact
    let htoa_disc = make_disc_audio(90, 0x2020);
    let mut htoa_drive = FakeCdDrive::new(toc.clone(), htoa_disc.clone());
    let info_htoa = gaps::detect_htoa(&mut htoa_drive, &toc, &CancelToken::new())
        .unwrap()
        .unwrap();
    assert!(info_htoa.has_audio);
    assert!(info_htoa.peak > 0.1);

    let opts = RipOptions { tracks: vec![0, 1], ..Default::default() };
    let mut out = MemoryOutput::default();
    let report = rip(
        &mut htoa_drive,
        &toc,
        &opts,
        &mut out,
        &EventCollector::default(),
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(report.tracks.len(), 2);
    assert_eq!(report.tracks[0].track, 0);
    assert_eq!(out.tracks[&0], htoa_disc[..50 * CD_SECTOR]);
    assert_eq!(out.tracks[&1], htoa_disc[50 * CD_SECTOR..90 * CD_SECTOR]);
}

#[test]
fn accuraterip_offset_detection_and_end_to_end_verification_and_log() {
    // 2 tracks long enough for frame 450 (500 sectors each)
    let toc = Toc {
        entries: vec![
            TocEntry { number: 1, control: 0, lba: 0 },
            TocEntry { number: 2, control: 0, lba: 500 },
        ],
        leadout: 1000,
        first_session_leadout: None,
    };
    let true_disc = make_disc_audio(1000, 0x4242);

    // Build ground-truth AccurateRip response from true_disc
    let t1_pcm = &true_disc[..500 * CD_SECTOR];
    let t2_pcm = &true_disc[500 * CD_SECTOR..1000 * CD_SECTOR];
    let (_t1_v1, t1_v2) = accuraterip::track_crcs(t1_pcm, true, false);
    let (_t2_v1, t2_v2) = accuraterip::track_crcs(t2_pcm, false, true);
    let t1_f450 = accuraterip::frame450_crc(&t1_pcm[450 * CD_SECTOR..451 * CD_SECTOR]).unwrap();
    let t2_f450 = accuraterip::frame450_crc(&t2_pcm[450 * CD_SECTOR..451 * CD_SECTOR]).unwrap();
    let ar_id = accuraterip::DiscId::from_toc(&toc).unwrap();

    let response = accuraterip::Response {
        pressings: vec![accuraterip::Pressing {
            track_count: 2,
            disc_id_1: ar_id.disc_id_1,
            disc_id_2: ar_id.disc_id_2,
            cddb_id: ar_id.cddb_id,
            tracks: vec![
                accuraterip::TrackEntry { confidence: 18, crc: t1_v2, offset_crc: t1_f450 },
                accuraterip::TrackEntry { confidence: 18, crc: t2_v2, offset_crc: t2_f450 },
            ],
        }],
    };

    // Drive has unknown hardware offset +30; detect it automatically!
    let mut drive = FakeCdDrive::new(toc.clone(), true_disc.clone());
    drive.hw_offset = 30;

    let detected = accuraterip::detect_offset(
        &mut drive,
        &toc,
        &response,
        -100..=100,
        &CancelToken::new(),
    )
    .unwrap()
    .expect("offset should be detected");
    assert_eq!(detected.offset, 30);
    assert_eq!(detected.matching_tracks, 2);

    // Now rip with the detected offset (even with overread=false, the 5-sector skip rule means
    // AccurateRip v2 matches BOTH track 1 and track 2!).
    let opts = RipOptions {
        read_offset: detected.offset,
        mode: RipMode::Secure,
        overread: false,
        ..Default::default()
    };
    let mut out = MemoryOutput::default();
    let mut report = rip(
        &mut drive,
        &toc,
        &opts,
        &mut out,
        &EventCollector::default(),
        &CancelToken::new(),
    )
    .unwrap();
    report.apply_accuraterip(&toc, &response);

    assert_eq!(
        report.tracks[0].verification,
        TrackVerification::AccurateRip { confidence: 18, version: 2 }
    );
    assert_eq!(
        report.tracks[1].verification,
        TrackVerification::AccurateRip { confidence: 18, version: 2 }
    );

    let log_text = log::format(&report, &toc, None, Some(&response));
    assert!(log::verify(&log_text));
    assert!(log_text.contains("AccurateRip v2, confidence 18"));
}

#[test]
fn paranoid_mode_recovers_silent_corruption_even_with_c2_enabled() {
    let toc = Toc {
        entries: vec![TocEntry { number: 1, control: 0, lba: 0 }],
        leadout: 30,
        first_session_leadout: None,
    };
    let true_disc = make_disc_audio(30, 0x7070);
    let mut drive = FakeCdDrive::new(toc.clone(), true_disc.clone());
    drive.c2_supported = true;
    drive.simulate_cache = true;
    // Drive fails to raise C2 flag on a corrupt read; Paranoid catches it via dual pass!
    drive.faults.insert(12, Fault::TransientSilent { remaining: 1, xor_byte: 300 });

    let opts = RipOptions {
        mode: RipMode::Paranoid,
        use_c2: true,
        max_rereads: 8,
        ..Default::default()
    };
    let mut out = MemoryOutput::default();
    let report = rip(
        &mut drive,
        &toc,
        &opts,
        &mut out,
        &EventCollector::default(),
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(out.tracks[&1], true_disc);
    assert_eq!(report.tracks[0].bad_sectors, 0);
    assert_eq!(report.tracks[0].recovered_sectors, 1);
}

#[test]
fn cancellation_aborts_rip_cleanly() {
    let toc = Toc {
        entries: vec![TocEntry { number: 1, control: 0, lba: 0 }],
        leadout: 20,
        first_session_leadout: None,
    };
    let mut drive = FakeCdDrive::new(toc.clone(), make_disc_audio(20, 0x1111));
    let cancel = CancelToken::new();
    cancel.cancel();

    let mut out = MemoryOutput::default();
    let err = rip(
        &mut drive,
        &toc,
        &RipOptions::default(),
        &mut out,
        &EventCollector::default(),
        &cancel,
    )
    .unwrap_err();
    assert!(matches!(err, Error::Cancelled));
}
