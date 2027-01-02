use super::cdb::*;
use super::parse::*;
use super::sense::*;
use super::*;
use crate::buf::{AlignedBuffer, is_aligned_for_mask};
use crate::types::{BdProfile, DvdProfile, MediaProfile, MediaState};
use mrr_core::TocEntry;
use std::collections::VecDeque;

// ---------------------------------------------------------------------------
// CDB builder tests
// ---------------------------------------------------------------------------

#[test]
fn cdb_builders_encode_mmc_bytes_correctly() {
    assert_eq!(test_unit_ready(), [0x00, 0, 0, 0, 0, 0]);
    assert_eq!(inquiry(96), [0x12, 0, 0, 0, 96, 0]);
    assert_eq!(start_stop_unit(true, false), [0x1B, 0, 0, 0, 0x02, 0]);
    assert_eq!(start_stop_unit(true, true), [0x1B, 0, 0, 0, 0x03, 0]);
    assert_eq!(prevent_allow_medium_removal(true), [0x1E, 0, 0, 0, 0x01, 0]);
    assert_eq!(prevent_allow_medium_removal(false), [0x1E, 0, 0, 0, 0x00, 0]);
    assert_eq!(read_capacity_10(), [0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(
        read_capacity_16(32),
        [0x9E, 0x10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 32, 0, 0]
    );
    assert_eq!(
        read_10(0x0102_0304, 0x0020),
        [0x28, 0, 0x01, 0x02, 0x03, 0x04, 0, 0x00, 0x20, 0]
    );
    assert_eq!(
        read_12(0x0102_0304, 0x0001_0002),
        [0xA8, 0, 0x01, 0x02, 0x03, 0x04, 0x00, 0x01, 0x00, 0x02, 0, 0]
    );
    assert_eq!(
        read_sub_channel(SUBCHANNEL_FORMAT_MCN, 0, 24),
        [0x42, 0x00, 0x40, 0x02, 0, 0, 0, 0, 24, 0]
    );
    assert_eq!(
        read_sub_channel(SUBCHANNEL_FORMAT_ISRC, 7, 24),
        [0x42, 0x00, 0x40, 0x03, 0, 0, 7, 0, 24, 0]
    );
    assert_eq!(
        read_toc(TOC_FORMAT_FULL, true, 1, 2048),
        [0x43, 0x02, 0x02, 0, 0, 0, 1, 0x08, 0x00, 0]
    );
    assert_eq!(
        read_toc(TOC_FORMAT_CD_TEXT, false, 0, 512),
        [0x43, 0x00, 0x05, 0, 0, 0, 0, 0x02, 0x00, 0]
    );
    assert_eq!(
        get_configuration(GET_CONFIG_RT_ALL, FEATURE_CD_READ, 128),
        [0x46, 0x00, 0x00, 0x1E, 0, 0, 0, 0x00, 0x80, 0]
    );
    assert_eq!(
        get_event_status_notification(EVENT_CLASS_MEDIA_MASK, 8),
        [0x4A, 0x01, 0, 0, 0x10, 0, 0, 0, 8, 0]
    );
    assert_eq!(
        read_disc_structure(DISC_STRUCT_MEDIA_DVD, 0, 0, DISC_STRUCT_FORMAT_DVD_COPYRIGHT, 8),
        [0xAD, 0x00, 0, 0, 0, 0, 0, 0x01, 0, 8, 0, 0]
    );
    assert_eq!(
        read_disc_structure(DISC_STRUCT_MEDIA_BD, 0, 0, DISC_STRUCT_FORMAT_AACS_MKB, 64),
        [0xAD, 0x01, 0, 0, 0, 0, 0, 0x83, 0, 64, 0, 0]
    );
    assert_eq!(set_cd_speed(0xFFFF), [0xBB, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0, 0, 0]);
    assert_eq!(set_streaming(28), [0xB6, 0, 0, 0, 0, 0, 0, 0, 0, 0, 28, 0]);
}

#[test]
fn read_cd_audio_encodes_negative_lba_and_c2_flag() {
    // -150 in two's complement BE = 0xFFFF_FF6A
    let neg = read_cd_audio(-150, 10, true);
    assert_eq!(neg, [0xBE, 0x04, 0xFF, 0xFF, 0xFF, 0x6A, 0x00, 0x00, 0x0A, 0xFA, 0x00, 0x00]);

    let pos = read_cd_audio(12345, 26, false);
    assert_eq!(pos, [0xBE, 0x04, 0x00, 0x00, 0x30, 0x39, 0x00, 0x00, 0x1A, 0xF8, 0x00, 0x00]);
}

#[test]
fn set_streaming_descriptor_handles_default_and_explicit_rate() {
    let restore = set_streaming_descriptor(None, 0xFFFF_FFFF);
    assert_eq!(restore[0], 0x04);
    assert!(restore[1..].iter().all(|&b| b == 0));

    let limited = set_streaming_descriptor(Some(4234), 100_000);
    assert_eq!(limited[0], 0x00);
    assert_eq!(u32::from_be_bytes(limited[8..12].try_into().unwrap()), 100_000);
    assert_eq!(u32::from_be_bytes(limited[12..16].try_into().unwrap()), 4234);
    assert_eq!(u32::from_be_bytes(limited[16..20].try_into().unwrap()), 1000);
}

// ---------------------------------------------------------------------------
// Sense decoding tests
// ---------------------------------------------------------------------------

#[test]
fn sense_fixed_format_decodes_info_and_description() {
    let mut raw = [0u8; 18];
    raw[0] = 0xF0; // valid=1, current fixed (0x70)
    raw[2] = SK_MEDIUM_ERROR;
    raw[3..7].copy_from_slice(&42_000u32.to_be_bytes());
    raw[7] = 10;
    raw[12] = 0x11;
    raw[13] = 0x05;

    let sense = SenseData::parse(&raw).expect("valid fixed sense");
    assert!(!sense.deferred);
    assert_eq!(sense.sense_key, SK_MEDIUM_ERROR);
    assert_eq!(sense.asc, 0x11);
    assert_eq!(sense.ascq, 0x05);
    assert_eq!(sense.info, Some(42_000));
    assert!(sense.is_medium_or_read_error());
    let text = sense.to_string();
    assert!(text.contains("MEDIUM ERROR"));
    assert!(text.contains("L-EC uncorrectable error"));
    assert!(text.contains("42000"));
}

#[test]
fn sense_descriptor_format_decodes_64bit_info_and_sks() {
    let mut raw = vec![
        0x72, // current descriptor format
        SK_NOT_READY,
        0x04, // ASC
        0x01, // ASCQ: becoming ready
        0,
        0,
        0,
        20, // additional length: 12 (info desc) + 8 (SKS desc)
        // Information descriptor (type 0x00, len 0x0A)
        0x00,
        0x0A,
        0x80, // valid
        0x00,
        0,
        0,
        0,
        0,
        0x00,
        0x01,
        0x00,
        0x00, // info = 65536
        // SKS descriptor (type 0x02, len 0x06)
        0x02,
        0x06,
        0x00,
        0x00,
        0x80, // SKSV=1
        0x40,
        0x00, // progress = 0x4000
        0x00,
    ];
    let sense = SenseData::parse(&raw).expect("valid descriptor sense");
    assert!(sense.is_becoming_ready());
    assert_eq!(sense.info, Some(65536));
    assert_eq!(sense.progress, Some(0x4000));

    // Truncated descriptor must not panic.
    raw.truncate(10);
    let truncated = SenseData::parse(&raw).expect("still parses header");
    assert_eq!(truncated.sense_key, SK_NOT_READY);
    assert_eq!(truncated.info, None);
    assert!(SenseData::parse(&[]).is_none());
    assert!(SenseData::parse(&[0x00, 0x01]).is_none());
}

// ---------------------------------------------------------------------------
// Parser unit tests
// ---------------------------------------------------------------------------

#[test]
fn parse_inquiry_and_bounds() {
    let mut buf = [b' '; 36];
    buf[0] = 0x05; // CD/DVD/BD-ROM
    buf[1] = 0x80; // removable
    buf[8..16].copy_from_slice(b"HL-DT-ST");
    buf[16..32].copy_from_slice(b"BD-RE  WH14NS40 ");
    buf[32..36].copy_from_slice(b"1.02");

    let inq = parse_inquiry(&buf).unwrap();
    assert_eq!(inq.peripheral_device_type, 0x05);
    assert!(inq.removable);
    assert_eq!(inq.vendor, "HL-DT-ST");
    assert_eq!(inq.model, "BD-RE  WH14NS40");
    assert_eq!(inq.firmware, "1.02");

    assert!(matches!(parse_inquiry(&buf[..20]), Err(Error::Malformed(_))));
}

#[test]
fn parse_get_configuration_profiles_and_features() {
    let mut body = Vec::new();
    // Feature 0x0000: Profile List (CD-ROM, DVD-ROM, BD-ROM)
    body.extend_from_slice(&[0x00, 0x00, 0x03, 12]);
    body.extend_from_slice(&[0x00, 0x08, 0x00, 0x00]); // CD-ROM
    body.extend_from_slice(&[0x00, 0x10, 0x00, 0x00]); // DVD-ROM
    body.extend_from_slice(&[0x00, 0x40, 0x01, 0x00]); // BD-ROM (current)
    // Feature 0x001E: CD Read (C2 + CD-Text supported)
    body.extend_from_slice(&[0x00, 0x1E, 0x00, 4, 0x03, 0, 0, 0]);
    // Feature 0x010D: AACS (current)
    body.extend_from_slice(&[0x01, 0x0D, 0x01, 4, 0x01, 0, 0, 0x01]);

    let mut data = Vec::new();
    data.extend_from_slice(&((body.len() + 4) as u32).to_be_bytes());
    data.extend_from_slice(&[0x00, 0x00, 0x00, 0x40]); // Current profile: BD-ROM
    data.extend_from_slice(&body);

    let cfg = parse_get_configuration(&data).unwrap();
    assert_eq!(cfg.current_profile, MediaProfile::Bd(BdProfile::Rom));
    assert!(cfg.reads_cd);
    assert!(cfg.reads_dvd);
    assert!(cfg.reads_bd);
    assert_eq!(cfg.supports_c2, Some(true));
    assert!(cfg.supports_cd_text);
    assert!(cfg.supports_aacs);
    assert!(cfg.aacs_current);
}

#[test]
fn parse_toc_format0_and_format2_multisession() {
    // Format 0: 2 audio tracks + lead-out
    let mut f0 = vec![0x00, 26, 1, 2]; // len = 2 + 3*8 = 26
    f0.extend_from_slice(&[0, 0x10, 1, 0, 0, 0, 0, 0]); // Track 1 audio @ LBA 0
    f0.extend_from_slice(&[0, 0x11, 2, 0, 0, 0, 0x3A, 0x98]); // Track 2 pre-emph @ LBA 15000
    f0.extend_from_slice(&[0, 0x10, 0xAA, 0, 0, 0, 0x75, 0x30]); // Lead-out @ LBA 30000
    let toc0 = parse_toc_format0(&f0).unwrap();
    assert_eq!(toc0.entries.len(), 2);
    assert_eq!(toc0.entries[0], TocEntry { number: 1, control: 0x00, lba: 0 });
    assert_eq!(toc0.entries[1], TocEntry { number: 2, control: 0x01, lba: 15000 });
    assert_eq!(toc0.leadout, 30000);
    assert_eq!(toc0.first_session_leadout, None);

    // Format 2: Enhanced CD (session 1 audio tracks 1-2, session 2 data track 3, plus ADR=5 entry to ignore)
    let mut descs = Vec::new();
    // Session 1, ADR=1, Track 1 @ 00:02:00 (LBA 0)
    descs.extend_from_slice(&[1, 0x10, 0, 1, 0, 0, 0, 0, 0, 2, 0]);
    // Session 1, ADR=1, Track 2 @ 03:02:00 (LBA 13500)
    descs.extend_from_slice(&[1, 0x10, 0, 2, 0, 0, 0, 0, 3, 2, 0]);
    // Session 1, ADR=5, Point 0xB0 (must be ignored)
    descs.extend_from_slice(&[1, 0x50, 0, 0xB0, 0, 0, 0, 0, 10, 0, 0]);
    // Session 1, ADR=1, Lead-out 0xA2 @ 06:02:00 (LBA 27000)
    descs.extend_from_slice(&[1, 0x10, 0, 0xA2, 0, 0, 0, 0, 6, 2, 0]);
    // Session 2, ADR=1, Data Track 3 (control=4) @ 08:34:00 (LBA 38400)
    descs.extend_from_slice(&[2, 0x14, 0, 3, 0, 0, 0, 0, 8, 34, 0]);
    // Session 2, ADR=1, Lead-out 0xA2 @ 10:02:00 (LBA 45000)
    descs.extend_from_slice(&[2, 0x14, 0, 0xA2, 0, 0, 0, 0, 10, 2, 0]);

    let mut f2 = Vec::new();
    f2.extend_from_slice(&((descs.len() + 2) as u16).to_be_bytes());
    f2.extend_from_slice(&[1, 2]);
    f2.extend_from_slice(&descs);

    let toc2 = parse_toc_format2(&f2).unwrap();
    assert_eq!(toc2.entries.len(), 3);
    assert!(toc2.entries[0].is_audio());
    assert!(toc2.entries[1].is_audio());
    assert!(!toc2.entries[2].is_audio());
    assert_eq!(toc2.entries[0].lba, 0);
    assert_eq!(toc2.entries[1].lba, 13500);
    assert_eq!(toc2.entries[2].lba, 38400);
    assert_eq!(toc2.first_session_leadout, Some(27000));
    assert_eq!(toc2.leadout, 45000);
}

#[test]
fn parse_cd_text_mcn_isrc_copyright_and_c2() {
    // CD-Text: 2 packs (36 bytes) + 4-byte header
    let mut cdtext = vec![0x00, 38, 0, 0];
    cdtext.extend(std::iter::repeat_n(0x80u8, 36));
    assert_eq!(parse_toc_format5(&cdtext).unwrap().unwrap().len(), 36);
    assert_eq!(parse_toc_format5(&[0, 2, 0, 0]).unwrap(), None);

    // MCN
    let mut mcn_raw = [0u8; 24];
    mcn_raw[8] = 0x80;
    mcn_raw[9..22].copy_from_slice(b"0075678279621");
    assert_eq!(parse_subchannel_mcn(&mcn_raw).unwrap().as_deref(), Some("0075678279621"));
    mcn_raw[8] = 0x00;
    assert_eq!(parse_subchannel_mcn(&mcn_raw).unwrap(), None);
    mcn_raw[8] = 0x80;
    mcn_raw[9..22].copy_from_slice(b"0000000000000");
    assert_eq!(parse_subchannel_mcn(&mcn_raw).unwrap(), None);

    // ISRC
    let mut isrc_raw = [0u8; 24];
    isrc_raw[8] = 0x80;
    isrc_raw[9..21].copy_from_slice(b"USRC17607839");
    assert_eq!(parse_subchannel_isrc(&isrc_raw).unwrap().as_deref(), Some("USRC17607839"));

    // DVD copyright
    let css_yes = [0x00, 0x06, 0x00, 0x00, 0x01, 0xFE, 0x00, 0x00];
    assert!(parse_dvd_copyright(&css_yes).unwrap().has_css());
    let css_no = [0x00, 0x06, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
    assert!(!parse_dvd_copyright(&css_no).unwrap().has_css());

    // BD AACS MKB
    let mkb_present = [0x00, 0x10, 0x00, 0x00, 0x10, 0x00, 0x00, 0x0C, 0x00, 0x00, 0x00, 0x46];
    assert!(parse_bd_aacs_mkb_present(&mkb_present).unwrap());
    let mkb_empty = [0x00, 0x02, 0x00, 0x00];
    assert!(!parse_bd_aacs_mkb_present(&mkb_empty).unwrap());

    // De-interleave C2
    let mut raw = Vec::new();
    for s in 0..2u8 {
        raw.extend(std::iter::repeat_n(0x10 + s, CD_SECTOR));
        raw.extend(std::iter::repeat_n(0xA0 + s, C2_BYTES));
    }
    let (pcm, c2) = deinterleave_cdda_c2(&raw, 2).unwrap();
    assert_eq!(pcm.len(), 2 * CD_SECTOR);
    assert_eq!(c2.len(), 2 * C2_BYTES);
    assert!(pcm[..CD_SECTOR].iter().all(|&b| b == 0x10));
    assert!(pcm[CD_SECTOR..].iter().all(|&b| b == 0x11));
    assert!(c2[..C2_BYTES].iter().all(|&b| b == 0xA0));
    assert!(c2[C2_BYTES..].iter().all(|&b| b == 0xA1));
}

// ---------------------------------------------------------------------------
// AlignedBuffer tests
// ---------------------------------------------------------------------------

#[test]
fn aligned_buffer_satisfies_dma_masks() {
    for align in [64, 512, 4096, 8192] {
        let mut buf = AlignedBuffer::new(32 * 1024, align);
        assert_eq!(buf.len(), 32 * 1024);
        assert!(is_aligned_for_mask(buf.as_mut_ptr(), align - 1));
        assert!(buf.as_slice().iter().all(|&b| b == 0));
        buf.as_mut_slice()[0] = 0x5A;
        assert_eq!(buf.as_slice()[0], 0x5A);
    }
    let empty = AlignedBuffer::new(0, 4096);
    assert!(empty.is_empty());
}

// ---------------------------------------------------------------------------
// MockTransport end-to-end ScsiDrive tests
// ---------------------------------------------------------------------------

type Handler = Box<dyn FnMut(&[u8], DataDirection, &mut [u8]) -> Result<ScsiResponse> + Send>;

struct MockTransport {
    max_transfer: usize,
    handlers: VecDeque<Handler>,
    recorded_cdbs: Vec<Vec<u8>>,
}

impl MockTransport {
    fn new(max_transfer: usize) -> Self {
        Self { max_transfer, handlers: VecDeque::new(), recorded_cdbs: Vec::new() }
    }

    fn push<F>(&mut self, f: F)
    where
        F: FnMut(&[u8], DataDirection, &mut [u8]) -> Result<ScsiResponse> + Send + 'static,
    {
        self.handlers.push_back(Box::new(f));
    }

    fn push_ok(&mut self, payload: Vec<u8>) {
        self.push(move |_, _, buf| {
            let n = payload.len().min(buf.len());
            buf[..n].copy_from_slice(&payload[..n]);
            Ok(ScsiResponse { status: STATUS_GOOD, sense: Vec::new(), transferred: n })
        });
    }

    fn push_sense(&mut self, sk: u8, asc: u8, ascq: u8) {
        self.push(move |_, _, _| {
            let mut sense = vec![0u8; 18];
            sense[0] = 0x70;
            sense[2] = sk;
            sense[7] = 10;
            sense[12] = asc;
            sense[13] = ascq;
            Ok(ScsiResponse { status: STATUS_CHECK_CONDITION, sense, transferred: 0 })
        });
    }
}

impl ScsiTransport for MockTransport {
    fn execute(
        &mut self,
        cdb: &[u8],
        dir: DataDirection,
        data: &mut [u8],
        _timeout: Duration,
    ) -> Result<ScsiResponse> {
        self.recorded_cdbs.push(cdb.to_vec());
        let mut handler = self
            .handlers
            .pop_front()
            .unwrap_or_else(|| panic!("unexpected SCSI command 0x{:02X} ({cdb:02X?})", cdb[0]));
        handler(cdb, dir, data)
    }

    fn max_transfer_bytes(&self) -> usize {
        self.max_transfer
    }
}

fn synthetic_inquiry() -> Vec<u8> {
    let mut b = vec![b' '; 36];
    b[0] = 0x05;
    b[1] = 0x80;
    b[8..16].copy_from_slice(b"HL-DT-ST");
    b[16..32].copy_from_slice(b"BD-RE  WH14NS40 ");
    b[32..36].copy_from_slice(b"1.02");
    b
}

fn synthetic_config(current_profile: u16, c2: bool) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&[0x00, 0x00, 0x03, 12]);
    body.extend_from_slice(&[0x00, 0x08, 0, 0, 0x00, 0x10, 0, 0, 0x00, 0x40, 0, 0]);
    body.extend_from_slice(&[0x00, 0x1E, 0, 4, if c2 { 0x03 } else { 0x01 }, 0, 0, 0]);
    let mut data = Vec::new();
    data.extend_from_slice(&((body.len() + 4) as u32).to_be_bytes());
    data.extend_from_slice(&[0, 0]);
    data.extend_from_slice(&current_profile.to_be_bytes());
    data.extend_from_slice(&body);
    data
}

fn init_mock_drive(
    profile: u16,
    c2: bool,
    sectors: Option<u32>,
    max_transfer: usize,
) -> ScsiDrive<MockTransport> {
    let mut t = MockTransport::new(max_transfer);
    t.push_ok(synthetic_inquiry());
    let cfg = synthetic_config(profile, c2);
    t.push_ok(cfg[..8].to_vec());
    t.push_ok(cfg);
    match sectors {
        Some(n) if n > 0 => {
            let mut cap = Vec::new();
            cap.extend_from_slice(&(n - 1).to_be_bytes());
            cap.extend_from_slice(&(SECTOR as u32).to_be_bytes());
            t.push_ok(cap);
        }
        _ => t.push_sense(SK_NOT_READY, 0x3A, 0x01),
    }
    ScsiDrive::init(t, "/dev/sr0".to_owned(), None).unwrap()
}

#[test]
fn init_with_empty_tray_succeeds_and_reports_media_states() {
    let mut drive = init_mock_drive(0x0000, true, None, 64 * 1024);
    assert_eq!(drive.sector_count(), 0);
    assert_eq!(drive.info().vendor, "HL-DT-ST");
    assert_eq!(drive.info().model, "BD-RE  WH14NS40");
    assert!(drive.info().reads_bd);

    // Tray open via GESN
    drive.transport_mut().push_ok(vec![0, 6, 0x04, 0x10, 0x00, 0x01, 0, 0]);
    assert_eq!(drive.media_state().unwrap(), MediaState::TrayOpen);

    // Closed & no disc via GESN
    drive.transport_mut().push_ok(vec![0, 6, 0x04, 0x10, 0x00, 0x00, 0, 0]);
    assert_eq!(drive.media_state().unwrap(), MediaState::NoDisc);

    // Media present + TUR becoming ready -> Loading
    drive.transport_mut().push_ok(vec![0, 6, 0x04, 0x10, 0x02, 0x02, 0, 0]);
    drive.transport_mut().push_sense(SK_NOT_READY, 0x04, 0x01);
    assert_eq!(drive.media_state().unwrap(), MediaState::Loading);

    // Media present + TUR UNIT ATTENTION then GOOD -> Ready (and refreshes capacity)
    drive.transport_mut().push_ok(vec![0, 6, 0x04, 0x10, 0x00, 0x02, 0, 0]);
    drive.transport_mut().push_sense(SK_UNIT_ATTENTION, 0x28, 0x00);
    drive.transport_mut().push_ok(Vec::new());
    let mut cap = Vec::new();
    cap.extend_from_slice(&999u32.to_be_bytes());
    cap.extend_from_slice(&(SECTOR as u32).to_be_bytes());
    drive.transport_mut().push_ok(cap);
    assert_eq!(drive.media_state().unwrap(), MediaState::Ready);
    assert_eq!(drive.sector_count(), 1000);
}

#[test]
fn unit_attention_retries_and_sector_chunking_isolates_bad_sector() {
    // Max transfer = 2 sectors (4096 bytes) so a 4-sector read splits into 2 chunks.
    let mut drive = init_mock_drive(0x0040, true, Some(100), 2 * SECTOR);

    // Chunk 1 (LBA 10..12): UNIT ATTENTION once, then succeeds with pattern 0x11 / 0x22.
    drive.transport_mut().push_sense(SK_UNIT_ATTENTION, 0x29, 0x00);
    let mut chunk1 = vec![0x11u8; SECTOR];
    chunk1.extend(std::iter::repeat_n(0x22u8, SECTOR));
    drive.transport_mut().push_ok(chunk1);

    // Chunk 2 (LBA 12..14): fails on multi-sector read, then single-sector fallback:
    // LBA 12 succeeds, LBA 13 fails all retries -> BadSector { lba: 13 }.
    drive.transport_mut().push_sense(SK_MEDIUM_ERROR, 0x11, 0x05);
    drive.transport_mut().push_ok(vec![0x33u8; SECTOR]); // LBA 12 ok
    for _ in 0..=SECTOR_RETRIES {
        drive.transport_mut().push_sense(SK_MEDIUM_ERROR, 0x11, 0x05); // LBA 13 fails
    }

    let mut buf = vec![0u8; 4 * SECTOR];
    let err = drive.read_sectors(10, &mut buf).unwrap_err();
    match err {
        Error::BadSector { lba, reason } => {
            assert_eq!(lba, 13);
            assert!(reason.contains("L-EC uncorrectable error"));
        }
        other => panic!("expected BadSector at 13, got {other:?}"),
    }
    assert!(buf[..SECTOR].iter().all(|&b| b == 0x11));
    assert!(buf[SECTOR..2 * SECTOR].iter().all(|&b| b == 0x22));
    assert!(buf[2 * SECTOR..3 * SECTOR].iter().all(|&b| b == 0x33));
}

#[test]
fn another_disc_is_not_read_on_from() {
    for (key, asc) in [(SK_UNIT_ATTENTION, 0x28), (SK_NOT_READY, 0x3A)] {
        let mut drive = init_mock_drive(0x0040, true, Some(100), 2 * SECTOR);
        // Right after a disc went in, the first answer may be that it is new.
        drive.transport_mut().push_sense(SK_UNIT_ATTENTION, 0x28, 0);
        drive.transport_mut().push_ok(vec![1; SECTOR]);
        let mut sector = vec![0; SECTOR];
        drive.read_sectors(10, &mut sector).unwrap();

        drive.transport_mut().push_sense(key, asc, 0);
        // By now there is a disc in the drive again, and it can be read.
        for _ in 0..8 {
            drive.transport_mut().push_ok(vec![2; SECTOR]);
        }
        for _ in 0..3 {
            assert!(matches!(drive.read_sectors(11, &mut sector), Err(Error::NoDisc)));
            assert!(matches!(drive.read_audio(11, 1, false), Err(Error::NoDisc)));
        }
    }
}

#[test]
fn a_drive_that_was_reset_reads_on_from_the_same_disc() {
    let mut drive = init_mock_drive(0x0040, true, Some(100), 2 * SECTOR);
    let transport = drive.transport_mut();
    transport.push_ok(vec![1; SECTOR]);
    transport.push_sense(SK_UNIT_ATTENTION, 0x28, 0);
    // Sector 10 again: first the drive spins up, then it holds what it held before.
    transport.push_sense(SK_NOT_READY, 0x04, 0x01);
    transport.push_ok(vec![1; SECTOR]);
    transport.push_ok(vec![2; SECTOR]);
    let mut sector = vec![0; SECTOR];
    drive.read_sectors(10, &mut sector).unwrap();
    drive.read_sectors(11, &mut sector).unwrap();
    assert!(sector.iter().all(|&b| b == 2));
}

/// A CD whose drive answers every read with success, but with zeros from the first bad sector on.
fn push_lying_reads(drive: &mut ScsiDrive<MockTransport>, bad: u32, times: usize) {
    for _ in 0..times {
        drive.transport_mut().push(move |cdb, _, buf| {
            buf.fill(0);
            let lba = u32::from_be_bytes(cdb[2..6].try_into().unwrap());
            if cdb[0] == 0x46 {
                buf.copy_from_slice(&synthetic_config(0x0008, true)[..buf.len()]);
            } else {
                let raw = cdb[0] == 0xBE;
                for (i, sector) in buf.chunks_exact_mut(if raw { CD_SECTOR } else { SECTOR }).enumerate() {
                    let at = lba + i as u32;
                    if at == bad {
                        break;
                    }
                    // Sector 13 is blank on the disc itself.
                    let fill = if at == 13 { 0 } else { at as u8 };
                    if raw {
                        sector[..12].copy_from_slice(&CD_SYNC);
                        sector[15] = 1;
                        sector[16..16 + SECTOR].fill(fill);
                    } else {
                        sector.fill(fill);
                    }
                }
            }
            Ok(ScsiResponse { status: STATUS_GOOD, sense: Vec::new(), transferred: buf.len() })
        });
    }
}

#[test]
fn zeros_reported_as_success_are_still_a_bad_sector() {
    let mut drive = init_mock_drive(0x0008, true, Some(100), 64 * 1024);
    push_lying_reads(&mut drive, 11, 40);
    let mut buf = vec![0u8; 4 * SECTOR];
    assert!(matches!(drive.read_sectors(10, &mut buf), Err(Error::BadSector { lba: 11, .. })));
    // The neighbours can still be read, including the one that really is blank.
    let mut buf = vec![9u8; 2 * SECTOR];
    drive.read_sectors(12, &mut buf).unwrap();
    assert_eq!((buf[0], buf[SECTOR]), (12, 0));
}

#[test]
fn read_sectors_reports_css_protected_without_wasting_retries() {
    let mut drive = init_mock_drive(0x0010, false, Some(100), 64 * 1024);
    drive.transport_mut().push_sense(SK_ILLEGAL_REQUEST, 0x6F, 0x03);
    let mut buf = vec![0u8; SECTOR];
    let err = drive.read_sectors(16, &mut buf).unwrap_err();
    assert!(matches!(err, Error::Protected { .. }));
}

#[test]
fn read_audio_supports_negative_lba_chunking_and_c2_deinterleave() {
    // Allow 2 sectors with C2 per transfer (2 * 2646 = 5292 bytes).
    let mut drive = init_mock_drive(0x0008, true, Some(500), 2 * (CD_SECTOR + C2_BYTES));

    let make_chunk = |tag: u8, n: usize| {
        let mut v = Vec::new();
        for i in 0..n {
            v.extend(std::iter::repeat_n(tag + i as u8, CD_SECTOR));
            v.extend(std::iter::repeat_n(0xF0 + i as u8, C2_BYTES));
        }
        v
    };
    drive.transport_mut().push_ok(make_chunk(0x10, 2)); // LBA -2, -1
    drive.transport_mut().push_ok(make_chunk(0x20, 1)); // LBA 0

    let audio = drive.read_audio(-2, 3, true).unwrap();
    assert_eq!(audio.pcm.len(), 3 * CD_SECTOR);
    let c2 = audio.c2.expect("C2 requested and supported");
    assert_eq!(c2.len(), 3 * C2_BYTES);
    assert!(audio.pcm[..CD_SECTOR].iter().all(|&b| b == 0x10));
    assert!(audio.pcm[2 * CD_SECTOR..].iter().all(|&b| b == 0x20));
    assert!(c2[..C2_BYTES].iter().all(|&b| b == 0xF0));

    // Verify exact CDBs sent for negative and zero LBAs.
    let read_cd_cdbs: Vec<&Vec<u8>> =
        drive.transport().recorded_cdbs.iter().filter(|c| c[0] == 0xBE).collect();
    assert_eq!(read_cd_cdbs.len(), 2);
    assert_eq!(i32::from_be_bytes(read_cd_cdbs[0][2..6].try_into().unwrap()), -2);
    assert_eq!(read_cd_cdbs[0][9], 0xFA);
    assert_eq!(i32::from_be_bytes(read_cd_cdbs[1][2..6].try_into().unwrap()), 0);
}

#[test]
fn dvd_css_and_bd_aacs_detection() {
    // DVD with CSS
    let mut dvd = init_mock_drive(0x0010, false, Some(1000), 64 * 1024);
    dvd.transport_mut().push_ok(synthetic_config(0x0010, false)[..8].to_vec());
    dvd.transport_mut().push_ok(vec![0, 6, 0, 0, 0x01, 0xFE, 0, 0]);
    assert_eq!(dvd.dvd_has_css().unwrap(), Some(true));
    // Non-BD returns None for blu_ray_has_aacs
    dvd.transport_mut().push_ok(synthetic_config(0x0010, false)[..8].to_vec());
    assert_eq!(dvd.blu_ray_has_aacs().unwrap(), None);

    // Blu-ray with AACS MKB
    let mut bd = init_mock_drive(0x0040, false, Some(1000), 64 * 1024);
    bd.transport_mut().push_ok(synthetic_config(0x0040, false)[..8].to_vec());
    bd.transport_mut().push_ok(vec![0, 12, 0, 0, 0x10, 0, 0, 0x0C, 0, 0, 0, 0x46]);
    assert_eq!(bd.blu_ray_has_aacs().unwrap(), Some(true));

    // Unencrypted BD-R where 0x83 returns 0x6F/0x01 (key not present)
    bd.transport_mut().push_ok(synthetic_config(0x0041, false)[..8].to_vec());
    bd.transport_mut().push_sense(SK_ILLEGAL_REQUEST, 0x6F, 0x01);
    assert_eq!(bd.blu_ray_has_aacs().unwrap(), Some(false));

    // Verify profile enum display & round-trip
    assert_eq!(MediaProfile::from_code(0x0010), MediaProfile::Dvd(DvdProfile::Rom));
    assert_eq!(MediaProfile::from_code(0x0040), MediaProfile::Bd(BdProfile::Rom));
    assert_eq!(MediaProfile::Dvd(DvdProfile::PlusRDl).code(), 0x002B);
}

#[test]
fn cd_metadata_toc_fallback_speed_and_tray_commands() {
    let mut drive = init_mock_drive(0x0008, false, Some(100), 64 * 1024);
    assert!(!drive.supports_c2());

    // TOC: format 2 fails with ILLEGAL REQUEST -> falls back to format 0.
    drive.transport_mut().push_sense(SK_ILLEGAL_REQUEST, 0x24, 0x00);
    let mut f0 = vec![0x00, 18, 1, 1];
    f0.extend_from_slice(&[0, 0x10, 1, 0, 0, 0, 0, 0]);
    f0.extend_from_slice(&[0, 0x10, 0xAA, 0, 0, 0, 0x03, 0xE8]);
    drive.transport_mut().push_ok(f0[..4].to_vec());
    drive.transport_mut().push_ok(f0);
    let toc = drive.toc().unwrap();
    assert_eq!(toc.entries.len(), 1);
    assert_eq!(toc.leadout, 1000);

    // CD-Text present
    let mut cdtext = vec![0, 20, 0, 0];
    cdtext.extend(std::iter::repeat_n(0x80u8, 18));
    drive.transport_mut().push_ok(cdtext[..4].to_vec());
    drive.transport_mut().push_ok(cdtext);
    assert_eq!(drive.cd_text().unwrap().unwrap().len(), 18);

    // ISRC & MCN
    let mut isrc = [0u8; 24];
    isrc[8] = 0x80;
    isrc[9..21].copy_from_slice(b"GBAYE0601498");
    drive.transport_mut().push_ok(isrc.to_vec());
    assert_eq!(drive.isrc(1).unwrap().as_deref(), Some("GBAYE0601498"));

    let mut mcn = [0u8; 24];
    mcn[8] = 0x80;
    mcn[9..22].copy_from_slice(b"5099923456789");
    drive.transport_mut().push_ok(mcn.to_vec());
    assert_eq!(drive.catalog_number().unwrap().as_deref(), Some("5099923456789"));

    // Speed control (8x -> 1411 kB/s): SET STREAMING succeeds, SET CD SPEED succeeds.
    drive.transport_mut().push_ok(Vec::new());
    drive.transport_mut().push_ok(Vec::new());
    drive.set_speed(Some(8)).unwrap();

    // Lock, eject (unlocks first then START STOP UNIT), close_tray.
    drive.transport_mut().push_ok(Vec::new());
    drive.lock_tray(true).unwrap();

    drive.transport_mut().push_ok(Vec::new()); // unlock
    drive.transport_mut().push_ok(Vec::new()); // eject
    drive.eject().unwrap();
    assert_eq!(drive.sector_count(), 0);

    drive.transport_mut().push_ok(Vec::new()); // load
    drive.close_tray().unwrap();

    // Verify READ CAPACITY(16) fallback when READ CAPACITY(10) returns u32::MAX.
    drive.transport_mut().push_ok(vec![0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0x08, 0]);
    let mut cap16 = vec![0u8; 32];
    cap16[0..8].copy_from_slice(&5_000_000_000u64.to_be_bytes());
    cap16[8..12].copy_from_slice(&(SECTOR as u32).to_be_bytes());
    drive.transport_mut().push_ok(cap16);
    assert_eq!(drive.refresh_capacity().unwrap(), 5_000_000_001);
}

#[test]
fn incompatible_medium_is_detected_via_check_condition_and_silent_request_sense() {
    // 1. Standard CHECK CONDITION with 02/30/00 (must report Incompatible, NOT Loading).
    let mut drive = init_mock_drive(0x0000, true, None, 64 * 1024);
    drive.transport_mut().push_ok(vec![0, 6, 0x04, 0x10, 0x00, 0x02, 0, 0]); // media present
    drive.transport_mut().push_sense(SK_NOT_READY, 0x30, 0x00); // TUR -> incompatible medium
    assert_eq!(drive.media_state().unwrap(), MediaState::Incompatible);

    // 2. Silent SATA/ATAPI controller bug (e.g. ASMedia ASM1061): TUR and READ CAPACITY return
    //    STATUS_GOOD with zeroed data, while explicit REQUEST SENSE reports 02/30/00.
    drive.transport_mut().push_ok(vec![0, 6, 0x04, 0x10, 0x00, 0x02, 0, 0]); // GESN media present
    drive.transport_mut().push_ok(Vec::new()); // TUR -> GOOD (swallowed error)
    drive.transport_mut().push_ok(vec![0; 8]); // READ CAPACITY -> GOOD, 0 sectors
    let mut sense = vec![0u8; 18];
    sense[0] = 0x70;
    sense[2] = SK_NOT_READY;
    sense[7] = 10;
    sense[12] = 0x30;
    sense[13] = 0x00;
    drive.transport_mut().push_ok(sense); // REQUEST SENSE -> 02/30/00
    assert_eq!(drive.media_state().unwrap(), MediaState::Incompatible);

    // 3. Audio CD with 0 data capacity still reports Ready when GET CONFIGURATION reports CD-ROM.
    drive.transport_mut().push_ok(vec![0, 6, 0x04, 0x10, 0x00, 0x02, 0, 0]); // GESN media present
    drive.transport_mut().push_ok(Vec::new()); // TUR -> GOOD
    drive.transport_mut().push_ok(vec![0; 8]); // READ CAPACITY -> 0
    let mut no_sense = vec![0u8; 18];
    no_sense[0] = 0x70;
    no_sense[7] = 10;
    drive.transport_mut().push_ok(no_sense); // REQUEST SENSE -> 00/00/00
    drive.transport_mut().push_ok(synthetic_config(0x0008, true)[..8].to_vec()); // CD-ROM profile
    assert_eq!(drive.media_state().unwrap(), MediaState::Ready);
}

#[test]
fn read_sectors_validates_buffer_alignment_and_bounds() {
    let mut drive = init_mock_drive(0x0040, false, Some(10), 64 * 1024);
    let mut bad_buf = vec![0u8; 100];
    assert!(drive.read_sectors(0, &mut bad_buf).is_err());

    let mut past_end = vec![0u8; 2 * SECTOR];
    assert!(drive.read_sectors(9, &mut past_end).is_err());

    // Empty read is a no-op.
    assert!(drive.read_sectors(0, &mut []).is_ok());
}

#[cfg(target_os = "linux")]
#[test]
fn linux_mount_and_cdrom_info_parsers() {
    use crate::platform::linux::{parse_cdrom_info_caps, parse_mounts_text, unescape_mount_field};

    assert_eq!(unescape_mount_field(r"/media/user/MY\040DISC\1341"), r"/media/user/MY DISC\1");
    let mounts = parse_mounts_text("/dev/sr0 /run/media/me/MOVIE\\040DISC udf ro 0 0\n");
    assert_eq!(mounts.len(), 1);
    assert_eq!(mounts[0].0, "/dev/sr0");
    assert_eq!(mounts[0].1, PathBuf::from("/run/media/me/MOVIE DISC"));

    let info = "CD-ROM information, Id: cdrom.c\n\
                drive name:\t\tsr0\tsr1\n\
                Can read DVD:\t\t1\t0\n";
    assert_eq!(parse_cdrom_info_caps(info, "sr0"), Some((true, true)));
    assert_eq!(parse_cdrom_info_caps(info, "sr1"), Some((true, false)));
    assert_eq!(parse_cdrom_info_caps(info, "sr2"), None);
}
