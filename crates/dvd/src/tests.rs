use crate::ifo::{
    AspectRatio, AudioFormat, VideoFormat, parse_dvd_time, parse_vmgi, parse_vtsi, ycbcr_to_rgb,
};
use crate::mpeg::{
    MASK_33, add_33, is_css_scrambled, make_padding_pack, parse_nav_pack, read_pts_dts, read_scr,
    rewrite_pack_timestamps, sub_33, write_pts_dts, write_scr,
};
use crate::vobsub::{SubtitleSink, VobSubWriter, format_vobsub_time};
use crate::{DvdScan, folder_reader, scan};
use mrr_core::{
    CancelToken, DirEntry, DiscFs, Error, Event, Extent, NullSink, ReadSeek, Result, SECTOR,
    SectorReader, StreamKind,
};
use std::collections::HashMap;
use std::io::Cursor;
use std::sync::{Arc, Mutex};
use std::time::Duration;

// ---------------------------------------------------------------------------
// Synthetic DVD-Video builders
// ---------------------------------------------------------------------------

struct MemFs {
    files: HashMap<String, (Vec<u8>, Option<Vec<Extent>>)>,
}

impl MemFs {
    fn new() -> Self {
        Self { files: HashMap::new() }
    }

    fn insert(&mut self, path: &str, data: Vec<u8>, extents: Option<Vec<Extent>>) {
        self.files.insert(path.to_ascii_uppercase(), (data, extents));
    }

    fn lookup(&self, path: &str) -> Result<&(Vec<u8>, Option<Vec<Extent>>)> {
        self.files
            .get(&path.trim_start_matches('/').to_ascii_uppercase())
            .ok_or_else(|| Error::NotFound(path.to_owned()))
    }
}

impl DiscFs for MemFs {
    fn volume_label(&self) -> String {
        "SYNTH_DVD".to_owned()
    }
    fn list(&mut self, _: &str) -> Result<Vec<DirEntry>> {
        Ok(Vec::new())
    }
    fn size(&mut self, path: &str) -> Result<u64> {
        Ok(self.lookup(path)?.0.len() as u64)
    }
    fn open(&mut self, path: &str) -> Result<Box<dyn ReadSeek>> {
        Ok(Box::new(Cursor::new(self.lookup(path)?.0.clone())))
    }
    fn extents(&mut self, path: &str) -> Result<Option<Vec<Extent>>> {
        Ok(self.lookup(path)?.1.clone())
    }
}

struct MemSectorReader {
    /// Disc sectors starting at `base_lba`.
    base_lba: u64,
    data: Vec<u8>,
    /// Remaining failures per absolute LBA (`u32::MAX` = permanently bad).
    fail_counts: HashMap<u64, u32>,
}

impl MemSectorReader {
    fn new(base_lba: u64, data: Vec<u8>) -> Self {
        Self {
            base_lba,
            data,
            fail_counts: HashMap::new(),
        }
    }
}

impl SectorReader for MemSectorReader {
    fn sector_count(&self) -> u64 {
        self.base_lba + (self.data.len() / SECTOR) as u64
    }

    fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
        let count = (buf.len() / SECTOR) as u64;
        for s in lba..lba + count {
            if let Some(rem) = self.fail_counts.get_mut(&s)
                && *rem > 0
            {
                if *rem != u32::MAX {
                    *rem -= 1;
                }
                return Err(Error::BadSector {
                    lba: s,
                    reason: "injected read error".to_owned(),
                });
            }
        }
        let rel = lba
            .checked_sub(self.base_lba)
            .ok_or_else(|| Error::BadSector { lba, reason: "before base".to_owned() })?;
        let start = (rel as usize) * SECTOR;
        let end = start + buf.len();
        if end > self.data.len() {
            return Err(Error::BadSector { lba, reason: "past end".to_owned() });
        }
        buf.copy_from_slice(&self.data[start..end]);
        Ok(())
    }
}

#[derive(Clone)]
struct SynthTitleSrp {
    multi_pgc: bool,
    nr_of_angles: u8,
    nr_of_ptts: u16,
    vts_nr: u8,
    vts_ttn: u8,
}

fn build_vmgi(nr_vts: u16, titles: &[SynthTitleSrp]) -> Vec<u8> {
    let mut buf = vec![0u8; 2 * SECTOR];
    buf[0..12].copy_from_slice(b"DVDVIDEO-VMG");
    buf[0x3E..0x40].copy_from_slice(&nr_vts.to_be_bytes());
    buf[0xC4..0xC8].copy_from_slice(&1u32.to_be_bytes()); // TT_SRPT at sector 1

    let tt = SECTOR;
    buf[tt..tt + 2].copy_from_slice(&(titles.len() as u16).to_be_bytes());
    let last_byte = (8 + titles.len() * 12).saturating_sub(1) as u32;
    buf[tt + 4..tt + 8].copy_from_slice(&last_byte.to_be_bytes());
    for (i, t) in titles.iter().enumerate() {
        let off = tt + 8 + i * 12;
        buf[off] = if t.multi_pgc { 0x40 } else { 0x00 };
        buf[off + 1] = t.nr_of_angles;
        buf[off + 2..off + 4].copy_from_slice(&t.nr_of_ptts.to_be_bytes());
        buf[off + 6] = t.vts_nr;
        buf[off + 7] = t.vts_ttn;
    }
    buf
}

#[derive(Clone)]
struct SynthCell {
    block_mode: u8,
    block_type: u8,
    interleaved: bool,
    stc_discontinuity: bool,
    bcd_time: [u8; 4],
    first_sector: u32,
    first_ilvu_end_sector: u32,
    last_sector: u32,
    vob_id: u16,
    cell_id: u8,
}

#[derive(Clone)]
struct SynthPgc {
    entry_id: u8,
    next_pgc_nr: u16,
    audio_control: [u16; 8],
    subp_control: [u32; 32],
    palette: [u32; 16],
    program_map: Vec<u8>,
    cells: Vec<SynthCell>,
}

struct SynthVtsi {
    video_b0: u8,
    video_b1: u8,
    audio_attrs: Vec<[u8; 8]>,
    subp_attrs: Vec<[u8; 6]>,
    ptts: Vec<Vec<(u16, u16)>>,
    pgcs: Vec<SynthPgc>,
}

fn build_vtsi(spec: &SynthVtsi) -> Vec<u8> {
    let mut buf = vec![0u8; 4 * SECTOR];
    buf[0..12].copy_from_slice(b"DVDVIDEO-VTS");
    buf[0xC8..0xCC].copy_from_slice(&1u32.to_be_bytes()); // VTS_PTT_SRPT at sector 1
    buf[0xCC..0xD0].copy_from_slice(&2u32.to_be_bytes()); // VTS_PGCIT at sector 2

    buf[0x200] = spec.video_b0;
    buf[0x201] = spec.video_b1;
    buf[0x203] = spec.audio_attrs.len() as u8;
    for (i, attr) in spec.audio_attrs.iter().enumerate() {
        buf[0x204 + i * 8..0x204 + (i + 1) * 8].copy_from_slice(attr);
    }
    buf[0x255] = spec.subp_attrs.len() as u8;
    for (i, attr) in spec.subp_attrs.iter().enumerate() {
        buf[0x256 + i * 6..0x256 + (i + 1) * 6].copy_from_slice(attr);
    }

    // Sector 1: VTS_PTT_SRPT
    let ptt_base = SECTOR;
    buf[ptt_base..ptt_base + 2].copy_from_slice(&(spec.ptts.len() as u16).to_be_bytes());
    let mut cursor = 8 + spec.ptts.len() * 4;
    for (i, list) in spec.ptts.iter().enumerate() {
        buf[ptt_base + 8 + i * 4..ptt_base + 12 + i * 4]
            .copy_from_slice(&(cursor as u32).to_be_bytes());
        for &(pgcn, pgn) in list {
            buf[ptt_base + cursor..ptt_base + cursor + 2].copy_from_slice(&pgcn.to_be_bytes());
            buf[ptt_base + cursor + 2..ptt_base + cursor + 4].copy_from_slice(&pgn.to_be_bytes());
            cursor += 4;
        }
    }
    let ptt_last = (cursor.saturating_sub(1)) as u32;
    buf[ptt_base + 4..ptt_base + 8].copy_from_slice(&ptt_last.to_be_bytes());

    // Sector 2..4: VTS_PGCIT
    let pgcit_base = 2 * SECTOR;
    buf[pgcit_base..pgcit_base + 2].copy_from_slice(&(spec.pgcs.len() as u16).to_be_bytes());
    let mut pgc_cursor = 8 + spec.pgcs.len() * 8;
    for (i, pgc) in spec.pgcs.iter().enumerate() {
        let srp = pgcit_base + 8 + i * 8;
        buf[srp] = pgc.entry_id;
        buf[srp + 4..srp + 8].copy_from_slice(&(pgc_cursor as u32).to_be_bytes());

        let off = pgcit_base + pgc_cursor;
        let prog_off = 236usize;
        let cell_pb_off = prog_off + pgc.program_map.len();
        let cell_pos_off = cell_pb_off + pgc.cells.len() * 24;
        let pgc_len = cell_pos_off + pgc.cells.len() * 4;
        if off + pgc_len > buf.len() {
            buf.resize((off + pgc_len).div_ceil(SECTOR) * SECTOR, 0);
        }

        buf[off + 2] = pgc.program_map.len() as u8;
        buf[off + 3] = pgc.cells.len() as u8;
        for (j, &ac) in pgc.audio_control.iter().enumerate() {
            buf[off + 0x0C + j * 2..off + 0x0E + j * 2].copy_from_slice(&ac.to_be_bytes());
        }
        for (j, &sc) in pgc.subp_control.iter().enumerate() {
            buf[off + 0x1C + j * 4..off + 0x20 + j * 4].copy_from_slice(&sc.to_be_bytes());
        }
        buf[off + 0x9C..off + 0x9E].copy_from_slice(&pgc.next_pgc_nr.to_be_bytes());
        for (j, &pal) in pgc.palette.iter().enumerate() {
            buf[off + 0xA4 + j * 4..off + 0xA8 + j * 4].copy_from_slice(&pal.to_be_bytes());
        }
        buf[off + 0xE6..off + 0xE8].copy_from_slice(&(prog_off as u16).to_be_bytes());
        buf[off + 0xE8..off + 0xEA].copy_from_slice(&(cell_pb_off as u16).to_be_bytes());
        buf[off + 0xEA..off + 0xEC].copy_from_slice(&(cell_pos_off as u16).to_be_bytes());

        buf[off + prog_off..off + prog_off + pgc.program_map.len()]
            .copy_from_slice(&pgc.program_map);

        for (j, c) in pgc.cells.iter().enumerate() {
            let cp = off + cell_pb_off + j * 24;
            let flags = ((c.block_mode & 0x03) << 6)
                | ((c.block_type & 0x03) << 4)
                | (if c.interleaved { 0x04 } else { 0 })
                | (if c.stc_discontinuity { 0x02 } else { 0 });
            buf[cp] = flags;
            buf[cp + 4..cp + 8].copy_from_slice(&c.bcd_time);
            buf[cp + 8..cp + 12].copy_from_slice(&c.first_sector.to_be_bytes());
            buf[cp + 12..cp + 16].copy_from_slice(&c.first_ilvu_end_sector.to_be_bytes());
            buf[cp + 16..cp + 20].copy_from_slice(&c.first_sector.to_be_bytes());
            buf[cp + 20..cp + 24].copy_from_slice(&c.last_sector.to_be_bytes());

            let pos = off + cell_pos_off + j * 4;
            buf[pos..pos + 2].copy_from_slice(&c.vob_id.to_be_bytes());
            buf[pos + 3] = c.cell_id;
        }

        pgc_cursor += pgc_len;
    }
    let pgcit_last = (pgc_cursor.saturating_sub(1)) as u32;
    buf[pgcit_base + 4..pgcit_base + 8].copy_from_slice(&pgcit_last.to_be_bytes());

    buf
}

#[allow(clippy::too_many_arguments)]
fn make_nav_pack(
    scr: u64,
    s_ptm: u32,
    e_ptm: u32,
    nv_lbn: u32,
    vobu_ea: u32,
    sml_category: u16,
    ilvu_ea: u32,
    ilvu_sa: u32,
    next_ilvu_size: u16,
) -> [u8; SECTOR] {
    let mut p = [0u8; SECTOR];
    p[0..4].copy_from_slice(&[0x00, 0x00, 0x01, 0xBA]);
    write_scr(&mut p, scr, 0);
    p[10..13].copy_from_slice(&[0x01, 0x89, 0xC3]);
    p[13] = 0xF8;
    // System header (24 bytes: 6 + 18) at 0x0E..0x26
    p[0x0E..0x14].copy_from_slice(&[0x00, 0x00, 0x01, 0xBB, 0x00, 0x12]);
    // PCI at 0x26: private_stream_2 (0xBF), length 0x03D4, substream 0x00
    p[0x26..0x2C].copy_from_slice(&[0x00, 0x00, 0x01, 0xBF, 0x03, 0xD4]);
    p[0x2C] = 0x00;
    let pci = 0x2D;
    p[pci..pci + 4].copy_from_slice(&nv_lbn.to_be_bytes());
    p[pci + 0x0C..pci + 0x10].copy_from_slice(&s_ptm.to_be_bytes());
    p[pci + 0x10..pci + 0x14].copy_from_slice(&e_ptm.to_be_bytes());
    // DSI at 0x400: private_stream_2 (0xBF), length 0x03FA, substream 0x01
    p[0x400..0x406].copy_from_slice(&[0x00, 0x00, 0x01, 0xBF, 0x03, 0xFA]);
    p[0x406] = 0x01;
    let dsi = 0x407;
    p[dsi + 0x04..dsi + 0x08].copy_from_slice(&nv_lbn.to_be_bytes());
    p[dsi + 0x08..dsi + 0x0C].copy_from_slice(&vobu_ea.to_be_bytes());
    p[dsi + 0x20..dsi + 0x22].copy_from_slice(&sml_category.to_be_bytes());
    p[dsi + 0x22..dsi + 0x26].copy_from_slice(&ilvu_ea.to_be_bytes());
    p[dsi + 0x26..dsi + 0x2A].copy_from_slice(&ilvu_sa.to_be_bytes());
    p[dsi + 0x2A..dsi + 0x2C].copy_from_slice(&next_ilvu_size.to_be_bytes());
    p
}

fn make_video_pack(
    scr: u64,
    pts: u64,
    dts: Option<u64>,
    marker: u8,
    scrambled: bool,
) -> [u8; SECTOR] {
    let mut p = [0u8; SECTOR];
    p[0..4].copy_from_slice(&[0x00, 0x00, 0x01, 0xBA]);
    write_scr(&mut p, scr, 42);
    p[10..13].copy_from_slice(&[0x01, 0x89, 0xC3]);
    p[13] = 0xF8;
    // Video PES packet (0xE0) filling the rest of the 2048-byte pack (2028 bytes).
    p[14..20].copy_from_slice(&[0x00, 0x00, 0x01, 0xE0, 0x07, 0xEC]);
    p[20] = if scrambled { 0x90 } else { 0x80 };
    if let Some(d) = dts {
        p[21] = 0xC0; // PTS + DTS
        p[22] = 10;
        write_pts_dts(&mut p[23..28], 0x30, pts);
        write_pts_dts(&mut p[28..33], 0x10, d);
        p[33] = marker;
    } else {
        p[21] = 0x80; // PTS only
        p[22] = 5;
        write_pts_dts(&mut p[23..28], 0x20, pts);
        p[28] = marker;
    }
    p
}

fn make_subpicture_pack(
    scr: u64,
    substream_id: u8,
    pts: Option<u64>,
    spu_payload: &[u8],
) -> [u8; SECTOR] {
    let mut p = [0xFFu8; SECTOR];
    p[0..4].copy_from_slice(&[0x00, 0x00, 0x01, 0xBA]);
    write_scr(&mut p, scr, 0);
    p[10..13].copy_from_slice(&[0x01, 0x89, 0xC3]);
    p[13] = 0xF8;

    let hdr_data_len = if pts.is_some() { 5usize } else { 0usize };
    let pes_payload_len = 3 + hdr_data_len + 1 + spu_payload.len();
    p[14..18].copy_from_slice(&[0x00, 0x00, 0x01, 0xBD]);
    p[18..20].copy_from_slice(&(pes_payload_len as u16).to_be_bytes());
    p[20] = 0x80;
    p[21] = if pts.is_some() { 0x80 } else { 0x00 };
    p[22] = hdr_data_len as u8;
    if let Some(t) = pts {
        write_pts_dts(&mut p[23..28], 0x20, t);
    }
    let sub_pos = 23 + hdr_data_len;
    p[sub_pos] = substream_id;
    p[sub_pos + 1..sub_pos + 1 + spu_payload.len()].copy_from_slice(spu_payload);

    // Fill remainder with a padding PES packet if enough room.
    let next = 20 + pes_payload_len;
    if next + 6 <= SECTOR {
        let pad_len = (SECTOR - next - 6) as u16;
        p[next..next + 4].copy_from_slice(&[0x00, 0x00, 0x01, 0xBE]);
        p[next + 4..next + 6].copy_from_slice(&pad_len.to_be_bytes());
    }
    p
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn scr_and_pts_roundtrip_including_33bit_edges() {
    let samples = [0u64, 1, 25_257, 90_000, (1u64 << 32) - 1, 1u64 << 32, MASK_33 - 10, MASK_33];
    for &v in &samples {
        let mut pack = [0u8; 14];
        pack[0..4].copy_from_slice(&[0x00, 0x00, 0x01, 0xBA]);
        write_scr(&mut pack, v, 299);
        assert_eq!(read_scr(&pack), Some((v, 299)));

        let mut ts = [0u8; 5];
        write_pts_dts(&mut ts, 0x20, v);
        assert_eq!(read_pts_dts(&ts), Some(v));
    }

    assert_eq!(add_33(MASK_33 - 100, 200), 99);
    assert_eq!(sub_33(99, MASK_33 - 100), 200);
}

#[test]
fn bcd_time_and_palette_conversion() {
    // PAL 25 fps: 01:02:03 and 10 frames -> 3723.400s
    let pal = parse_dvd_time(&[0x01, 0x02, 0x03, 0x40 | 0x10], VideoFormat::Pal);
    assert_eq!(pal, Duration::from_millis(3_723_400));

    // NTSC 29.97 fps: 00:00:10 and 15 frames
    let ntsc = parse_dvd_time(&[0x00, 0x00, 0x10, 0xC0 | 0x15], VideoFormat::Ntsc);
    assert!((ntsc.as_secs_f64() - (10.0 + 15.0 / (30_000.0 / 1001.0))).abs() < 1e-6);

    // Invalid BCD never panics
    assert_eq!(parse_dvd_time(&[0xFF, 0xFF, 0xFF, 0xFF], VideoFormat::Ntsc), Duration::ZERO);

    // Palette conversion: pure zero -> black, Y=235 Cr=128 Cb=128 -> white, Y=16 Cr=128 Cb=128 -> black
    assert_eq!(ycbcr_to_rgb(0x0000_0000), 0x0000_0000);
    assert_eq!(ycbcr_to_rgb(0x0010_8080), 0x0000_0000);
    assert_eq!(ycbcr_to_rgb(0x00EB_8080), 0x00FF_FFFF);
}

#[test]
fn ifo_scan_streams_multi_pgc_bup_fallback_and_skip_nonsense() {
    let mut fs = MemFs::new();

    // 4 titles:
    // Title 1: valid 16:9 NTSC multi-PGC title (2 PGCs, 3 chapters)
    // Title 2: nonsense (0 cells)
    // Title 3: nonsense (cell past VOB end)
    // Title 4: nonsense (invalid VTS 9)
    let vmgi = build_vmgi(
        1,
        &[
            SynthTitleSrp { multi_pgc: true, nr_of_angles: 1, nr_of_ptts: 3, vts_nr: 1, vts_ttn: 1 },
            SynthTitleSrp { multi_pgc: false, nr_of_angles: 1, nr_of_ptts: 1, vts_nr: 1, vts_ttn: 2 },
            SynthTitleSrp { multi_pgc: false, nr_of_angles: 1, nr_of_ptts: 1, vts_nr: 1, vts_ttn: 3 },
            SynthTitleSrp { multi_pgc: false, nr_of_angles: 1, nr_of_ptts: 1, vts_nr: 9, vts_ttn: 1 },
        ],
    );

    // Corrupt VIDEO_TS.IFO so scan must fall back to VIDEO_TS.BUP!
    fs.insert("VIDEO_TS/VIDEO_TS.IFO", vec![0u8; 32], None);
    fs.insert("VIDEO_TS/VIDEO_TS.BUP", vmgi, None);

    // Audio attrs:
    // 0: AC-3 5.1 English normal (enabled -> 0x80)
    // 1: DTS 5.1 Japanese (DISABLED in PGC -> must NOT appear!)
    // 2: LPCM 2ch 24-bit 48kHz French director's comments (enabled, stream_nr=2 -> 0xA2)
    // 3: MPEG-1 Audio stereo German (enabled, stream_nr=1 -> 0xC1)
    let audio_attrs = vec![
        [0x04, 0x05, b'e', b'n', 0, 1, 0, 0], // AC-3, lang_type=1, 6ch (5+1)
        [0xC4, 0x05, b'j', b'a', 0, 1, 0, 0], // DTS (6<<5=0xC0), disabled
        [0x84, 0x81, b'f', b'r', 0, 3, 0, 0], // LPCM (4<<5=0x80), 24-bit (2<<6=0x80), 2ch, director's comments
        [0x44, 0x01, b'd', b'e', 0, 1, 0, 0], // MPEG-1 (2<<5=0x40), 2ch
    ];

    // Subp attrs:
    // 0: English SDH/hearing impaired (enabled, wide=0, lb=1 -> 0x20)
    // 1: Spanish forced (DISABLED -> must NOT appear)
    // 2: French forced (enabled, wide=2, lb=3 -> 0x22)
    let subp_attrs = vec![
        [0x01, 0, b'e', b'n', 0, 5],  // Hearing impaired
        [0x01, 0, b'e', b's', 0, 9],  // Disabled
        [0x01, 0, b'f', b'r', 0, 9],  // Forced
    ];

    let mut audio_ctrl = [0u16; 8];
    audio_ctrl[0] = 0x8000; // AC-3 -> 0x80
    audio_ctrl[2] = 0x8000 | (2 << 8); // LPCM -> 0xA2
    audio_ctrl[3] = 0x8000 | (1 << 8); // MPEG -> 0xC1

    let mut subp_ctrl = [0u32; 32];
    subp_ctrl[0] = 0x8000_0000 | (1 << 8); // wide=0 -> 0x20, letterbox=1
    subp_ctrl[2] = 0x8000_0000 | (2 << 24) | (2 << 16) | (3 << 8); // wide=2 -> 0x22

    let pgc1 = SynthPgc {
        entry_id: 0x81,
        next_pgc_nr: 2,
        audio_control: audio_ctrl,
        subp_control: subp_ctrl,
        palette: [0x00EB_8080; 16],
        program_map: vec![1, 2],
        cells: vec![
            SynthCell {
                block_mode: 0,
                block_type: 0,
                interleaved: false,
                stc_discontinuity: false,
                bcd_time: [0x00, 0x00, 0x10, 0xC0], // 10s
                first_sector: 0,
                first_ilvu_end_sector: 0,
                last_sector: 3,
                vob_id: 1,
                cell_id: 1,
            },
            SynthCell {
                block_mode: 0,
                block_type: 0,
                interleaved: false,
                stc_discontinuity: false,
                bcd_time: [0x00, 0x00, 0x15, 0xC0], // 15s
                first_sector: 4,
                first_ilvu_end_sector: 0,
                last_sector: 7,
                vob_id: 1,
                cell_id: 2,
            },
        ],
    };
    let pgc2 = SynthPgc {
        entry_id: 0x01,
        next_pgc_nr: 0,
        audio_control: audio_ctrl,
        subp_control: subp_ctrl,
        palette: [0x00EB_8080; 16],
        program_map: vec![1],
        cells: vec![SynthCell {
            block_mode: 0,
            block_type: 0,
            interleaved: false,
            stc_discontinuity: true,
            bcd_time: [0x00, 0x00, 0x20, 0xC0], // 20s
            first_sector: 8,
            first_ilvu_end_sector: 0,
            last_sector: 11,
            vob_id: 2,
            cell_id: 1,
        }],
    };
    let pgc_empty = SynthPgc {
        entry_id: 0x82,
        next_pgc_nr: 0,
        audio_control: [0; 8],
        subp_control: [0; 32],
        palette: [0; 16],
        program_map: vec![],
        cells: vec![],
    };
    let pgc_oob = SynthPgc {
        entry_id: 0x83,
        next_pgc_nr: 0,
        audio_control: [0; 8],
        subp_control: [0; 32],
        palette: [0; 16],
        program_map: vec![1],
        cells: vec![SynthCell {
            block_mode: 0,
            block_type: 0,
            interleaved: false,
            stc_discontinuity: false,
            bcd_time: [0x00, 0x00, 0x05, 0xC0],
            first_sector: 0,
            first_ilvu_end_sector: 0,
            last_sector: 999, // outside VOB!
            vob_id: 1,
            cell_id: 1,
        }],
    };

    let vtsi = build_vtsi(&SynthVtsi {
        // MPEG-2 (1<<6=0x40), NTSC (0<<4), 16:9 (3<<2=0x0C) => 0x4C; picture_size=0 (720x480)
        video_b0: 0x4C,
        video_b1: 0x00,
        audio_attrs,
        subp_attrs,
        ptts: vec![
            vec![(1, 1), (1, 2), (2, 1)], // Title 1 spans PGC 1 & PGC 2
            vec![(3, 1)],                 // Title 2: empty PGC
            vec![(4, 1)],                 // Title 3: OOB cell
        ],
        pgcs: vec![pgc1, pgc2, pgc_empty, pgc_oob],
    });
    fs.insert("VIDEO_TS/VTS_01_0.IFO", vtsi, None);
    fs.insert("VIDEO_TS/VTS_01_1.VOB", vec![0u8; 12 * SECTOR], None);

    let result = scan(&mut fs).expect("scan succeeds despite nonsense titles and corrupt VIDEO_TS.IFO");
    assert_eq!(result.titles.len(), 1);
    let t = &result.titles[0];
    assert_eq!(t.id, 1);
    assert_eq!(t.origin, "VTS 01, PGCs 1,2");
    assert_eq!(t.duration, Duration::from_secs(45));
    assert_eq!(
        t.chapters,
        vec![Duration::ZERO, Duration::from_secs(10), Duration::from_secs(25)]
    );
    assert_eq!(t.segments, "1/1,1/2,2/1");

    // Streams: 1 video + 3 enabled audio + 2 enabled subpicture = 6 streams
    assert_eq!(t.streams.len(), 6);
    assert_eq!(t.streams[0].kind, StreamKind::Video);
    assert_eq!(t.streams[0].id, 0xE0);
    assert_eq!(t.streams[0].codec, "MPEG-2");
    assert_eq!(t.streams[0].width, 720);
    assert_eq!(t.streams[0].height, 480);
    assert_eq!(t.streams[0].aspect, "16:9");

    assert_eq!(t.streams[1].id, 0x80);
    assert_eq!(t.streams[1].codec, "AC-3");
    assert_eq!(t.streams[1].language, "eng");
    assert_eq!(t.streams[1].channels, 6);
    assert_eq!(t.streams[1].layout, "5.1");
    assert!(t.streams[1].default);

    assert_eq!(t.streams[2].id, 0xA2);
    assert_eq!(t.streams[2].codec, "LPCM");
    assert_eq!(t.streams[2].language, "fre");
    assert_eq!(t.streams[2].bits, 24);
    assert!(t.streams[2].commentary);
    assert_eq!(t.streams[2].note, "Director's comments");

    assert_eq!(t.streams[3].id, 0xC1);
    assert_eq!(t.streams[3].codec, "MPEG-1 Audio");
    assert_eq!(t.streams[3].language, "ger");

    assert_eq!(t.streams[4].kind, StreamKind::Subtitle);
    assert_eq!(t.streams[4].id, 0x20);
    assert_eq!(t.streams[4].language, "eng");
    assert_eq!(t.streams[4].note, "Hearing impaired");

    assert_eq!(t.streams[5].id, 0x22);
    assert_eq!(t.streams[5].language, "fre");
    assert!(t.streams[5].forced);
}

#[test]
fn truncated_and_malformed_ifos_never_panic() {
    let valid_vmgi = build_vmgi(
        1,
        &[SynthTitleSrp { multi_pgc: false, nr_of_angles: 1, nr_of_ptts: 1, vts_nr: 1, vts_ttn: 1 }],
    );
    for len in [0, 1, 11, 12, 100, 0x100, SECTOR, SECTOR + 7, SECTOR + 12] {
        assert!(matches!(parse_vmgi(&valid_vmgi[..len]), Err(Error::Malformed(_))));
    }

    let valid_vtsi = build_vtsi(&SynthVtsi {
        video_b0: 0x50, // MPEG-2 PAL 4:3
        video_b1: 0x02, // letterboxed
        audio_attrs: vec![],
        subp_attrs: vec![],
        ptts: vec![vec![(1, 1)]],
        pgcs: vec![SynthPgc {
            entry_id: 0x81,
            next_pgc_nr: 0,
            audio_control: [0; 8],
            subp_control: [0; 32],
            palette: [0; 16],
            program_map: vec![1],
            cells: vec![SynthCell {
                block_mode: 0,
                block_type: 0,
                interleaved: false,
                stc_discontinuity: false,
                bcd_time: [0, 0, 5, 0x40],
                first_sector: 0,
                first_ilvu_end_sector: 0,
                last_sector: 1,
                vob_id: 1,
                cell_id: 1,
            }],
        }],
    });
    let parsed = parse_vtsi(&valid_vtsi).unwrap();
    assert_eq!(parsed.video_attr.format, VideoFormat::Pal);
    assert_eq!(parsed.video_attr.aspect, AspectRatio::FourThree);
    assert!(parsed.video_attr.letterboxed);
    assert_eq!(parsed.video_attr.height, 576);
    assert_eq!(AudioFormat::Dts.base_stream_id(), 0x88);

    for len in [0, 12, 0x200, 0x315, SECTOR + 4, 2 * SECTOR + 10, 2 * SECTOR + 200] {
        assert!(matches!(parse_vtsi(&valid_vtsi[..len]), Err(Error::Malformed(_))));
    }
}

#[test]
fn copy_title_rewrites_clock_across_cell_join_and_drops_nav_packs() {
    // Cell 1 (sectors 0..=2): NAV(s=90000, e=180000, scr=85000), video(scr=85000, pts=90000, dts=87000), video(scr=130000, pts=135000)
    // Cell 2 (sectors 3..=4): VOB ID 2, clock resets! NAV(s=10000, e=100000, scr=5000), video(scr=5000, pts=10000, dts=7000)
    let mut vob = Vec::new();
    vob.extend_from_slice(&make_nav_pack(85_000, 90_000, 180_000, 0, 2, 0, 0, 0, 0));
    vob.extend_from_slice(&make_video_pack(85_000, 90_000, Some(87_000), 0xA1, false));
    vob.extend_from_slice(&make_video_pack(130_000, 135_000, None, 0xA2, false));
    vob.extend_from_slice(&make_nav_pack(5_000, 10_000, 100_000, 3, 1, 0, 0, 0, 0));
    vob.extend_from_slice(&make_video_pack(5_000, 10_000, Some(7_000), 0xB1, false));

    let base_lba = 500u64;
    let scan_res = build_single_title_scan(
        vec![
            SynthCell {
                block_mode: 0,
                block_type: 0,
                interleaved: false,
                stc_discontinuity: false,
                bcd_time: [0, 0, 1, 0xC0],
                first_sector: 0,
                first_ilvu_end_sector: 0,
                last_sector: 2,
                vob_id: 1,
                cell_id: 1,
            },
            SynthCell {
                block_mode: 0,
                block_type: 0,
                interleaved: false,
                stc_discontinuity: true,
                bcd_time: [0, 0, 1, 0xC0],
                first_sector: 3,
                first_ilvu_end_sector: 0,
                last_sector: 4,
                vob_id: 2,
                cell_id: 1,
            },
        ],
        vob.len(),
        Some(vec![Extent { lba: base_lba, bytes: vob.len() as u64 }]),
    );

    let mut reader = MemSectorReader::new(base_lba, vob);
    let mut out = Vec::new();
    let events: Arc<Mutex<Vec<Event>>> = Arc::new(Mutex::new(Vec::new()));
    let ev_clone = Arc::clone(&events);
    let sink = move |e: Event| ev_clone.lock().unwrap().push(e);

    let stats = scan_res
        .copy_title(1, &mut reader, &mut out, None, &sink, &CancelToken::new())
        .expect("copy_title succeeds");

    assert_eq!(stats.nav_packs_dropped, 2);
    assert_eq!(stats.sectors_read, 5);
    assert_eq!(out.len(), 3 * SECTOR);

    // Verify no NAV packs remain and timestamps are continuous across the cell join.
    let p0 = &out[0..SECTOR];
    let p1 = &out[SECTOR..2 * SECTOR];
    let p2 = &out[2 * SECTOR..3 * SECTOR];
    assert!(parse_nav_pack(p0).is_none());
    assert!(parse_nav_pack(p1).is_none());
    assert!(parse_nav_pack(p2).is_none());

    // Cell 1 lead = 90000 - 85000 = 5000 => delta1 = 5000 - 90000
    assert_eq!(read_scr(p0), Some((0, 42)));
    assert_eq!(read_pts_dts(&p0[23..28]), Some(5_000));
    assert_eq!(read_pts_dts(&p0[28..33]), Some(2_000));
    assert_eq!(p0[33], 0xA1);

    assert_eq!(read_scr(p1), Some((45_000, 42)));
    assert_eq!(read_pts_dts(&p1[23..28]), Some(50_000));
    assert_eq!(p1[28], 0xA2);

    // Cell 1 ended at 5000 + (180000 - 90000) = 95000; Cell 2 starts at 95000!
    assert_eq!(read_scr(p2), Some((90_000, 42)));
    assert_eq!(read_pts_dts(&p2[23..28]), Some(95_000));
    assert_eq!(read_pts_dts(&p2[28..33]), Some(92_000));
    assert_eq!(p2[33], 0xB1);

    // Progress event should report absolute LBA in [base_lba, base_lba + 4].
    let evs = events.lock().unwrap();
    assert!(evs.iter().any(|e| matches!(
        e,
        Event::Progress(p) if p.done > 0 && p.lba.is_some_and(|l| l >= base_lba && l < base_lba + 5)
    )));
}

#[test]
fn timestamp_rewrite_33bit_wrap() {
    // Delta shifts timestamps right across the 2^33 boundary.
    let near_wrap = MASK_33 - 20_000;
    let delta = 50_000u64;
    let mut pack = make_video_pack(near_wrap - 5_000, near_wrap, Some(near_wrap - 3_000), 0x55, false);
    rewrite_pack_timestamps(&mut pack, delta).expect("rewrite succeeds");

    assert_eq!(read_scr(&pack), Some((add_33(near_wrap - 5_000, delta), 42)));
    assert_eq!(read_pts_dts(&pack[23..28]), Some(add_33(near_wrap, delta)));
    assert_eq!(read_pts_dts(&pack[28..33]), Some(add_33(near_wrap - 3_000, delta)));

    // Verify full copy_title when Cell 1's SCR/PTS sit near 2^33 - 10000 and wrap into Cell 2.
    let s1 = MASK_33 - 5_000;
    let mut vob = Vec::new();
    // PCI stores low 32 bits; align_to_scr aligns in_s to bit 32!
    vob.extend_from_slice(&make_nav_pack(s1 - 2_000, (s1 & 0xFFFF_FFFF) as u32, ((s1 + 90_000) & 0xFFFF_FFFF) as u32, 0, 2, 0, 0, 0, 0));
    vob.extend_from_slice(&make_video_pack(s1 - 2_000, s1, None, 0x11, false));
    vob.extend_from_slice(&make_video_pack(add_33(s1, 30_000), add_33(s1, 45_000), None, 0x22, false));

    let scan_res = build_single_title_scan(
        vec![SynthCell {
            block_mode: 0,
            block_type: 0,
            interleaved: false,
            stc_discontinuity: false,
            bcd_time: [0, 0, 1, 0xC0],
            first_sector: 0,
            first_ilvu_end_sector: 0,
            last_sector: 2,
            vob_id: 1,
            cell_id: 1,
        }],
        vob.len(),
        Some(vec![Extent { lba: 0, bytes: vob.len() as u64 }]),
    );
    let mut reader = MemSectorReader::new(0, vob);
    let mut out = Vec::new();
    scan_res
        .copy_title(1, &mut reader, &mut out, None, &NullSink, &CancelToken::new())
        .expect("wrap copy succeeds");

    let p0 = &out[0..SECTOR];
    let p1 = &out[SECTOR..2 * SECTOR];
    // Lead = 2000 -> p0 PTS = 2000, p1 PTS = 47000 (exact 45000 tick delta across the 33-bit wrap!).
    assert_eq!(read_pts_dts(&p0[23..28]), Some(2_000));
    assert_eq!(read_pts_dts(&p1[23..28]), Some(47_000));
}

#[test]
fn multi_angle_ilvu_traversal_follows_chosen_angle_only() {
    // Interleaved layout across 8 sectors:
    //   0..=1: Angle 1 ILVU 1 (NAV at 0: ilvu_ea=1, ilvu_sa=4 -> sector 4, size=2; video marker 0x11)
    //   2..=3: Angle 2 ILVU 1 (NAV at 2: ilvu_ea=1, ilvu_sa=4 -> sector 6, size=2; video marker 0x21)
    //   4..=5: Angle 1 ILVU 2 (NAV at 4: ilvu_ea=1, ilvu_sa=0xFFFFFFFF, unit_end; video marker 0x12)
    //   6..=7: Angle 2 ILVU 2 (NAV at 6: ilvu_ea=1, ilvu_sa=0xFFFFFFFF, unit_end; video marker 0x22)
    let mut vob = Vec::new();
    vob.extend_from_slice(&make_nav_pack(0, 90_000, 180_000, 0, 1, 0x6000, 1, 4, 2));
    vob.extend_from_slice(&make_video_pack(0, 90_000, None, 0x11, false));
    vob.extend_from_slice(&make_nav_pack(0, 90_000, 180_000, 2, 1, 0x6000, 1, 4, 2));
    vob.extend_from_slice(&make_video_pack(0, 90_000, None, 0x21, false));
    vob.extend_from_slice(&make_nav_pack(90_000, 180_000, 270_000, 4, 1, 0x5000, 1, u32::MAX, 0));
    vob.extend_from_slice(&make_video_pack(90_000, 180_000, None, 0x12, false));
    vob.extend_from_slice(&make_nav_pack(90_000, 180_000, 270_000, 6, 1, 0x5000, 1, u32::MAX, 0));
    vob.extend_from_slice(&make_video_pack(90_000, 180_000, None, 0x22, false));

    let cells = vec![
        SynthCell {
            block_mode: 1, // first cell in angle block (Angle 1)
            block_type: 1,
            interleaved: true,
            stc_discontinuity: false,
            bcd_time: [0, 0, 2, 0xC0],
            first_sector: 0,
            first_ilvu_end_sector: 1,
            last_sector: 5,
            vob_id: 1,
            cell_id: 1,
        },
        SynthCell {
            block_mode: 3, // last cell in angle block (Angle 2)
            block_type: 1,
            interleaved: true,
            stc_discontinuity: false,
            bcd_time: [0, 0, 2, 0xC0],
            first_sector: 2,
            first_ilvu_end_sector: 3,
            last_sector: 7,
            vob_id: 2,
            cell_id: 1,
        },
    ];

    let scan_res = build_single_title_scan(
        cells,
        vob.len(),
        Some(vec![Extent { lba: 0, bytes: vob.len() as u64 }]),
    );
    assert_eq!(scan_res.titles[0].angles, 2);

    // Angle 1 -> markers 0x11, 0x12
    let mut reader1 = MemSectorReader::new(0, vob.clone());
    let mut out1 = Vec::new();
    scan_res
        .copy_title_angle(1, 1, &mut reader1, &mut out1, None, &NullSink, &CancelToken::new())
        .expect("angle 1 copy succeeds");
    assert_eq!(out1.len(), 2 * SECTOR);
    assert_eq!(out1[28], 0x11);
    assert_eq!(out1[SECTOR + 28], 0x12);

    // Angle 2 -> markers 0x21, 0x22
    let mut reader2 = MemSectorReader::new(0, vob);
    let mut out2 = Vec::new();
    scan_res
        .copy_title_angle(1, 2, &mut reader2, &mut out2, None, &NullSink, &CancelToken::new())
        .expect("angle 2 copy succeeds");
    assert_eq!(out2.len(), 2 * SECTOR);
    assert_eq!(out2[28], 0x21);
    assert_eq!(out2[SECTOR + 28], 0x22);
}

#[test]
fn css_scrambled_pack_gives_protected_error() {
    let scrambled = make_video_pack(0, 90_000, None, 0xEE, true);
    assert!(is_css_scrambled(&scrambled));

    let mut vob = Vec::new();
    vob.extend_from_slice(&make_nav_pack(0, 90_000, 180_000, 0, 1, 0, 0, 0, 0));
    vob.extend_from_slice(&scrambled);

    let scan_res = build_single_title_scan(
        vec![SynthCell {
            block_mode: 0,
            block_type: 0,
            interleaved: false,
            stc_discontinuity: false,
            bcd_time: [0, 0, 1, 0xC0],
            first_sector: 0,
            first_ilvu_end_sector: 0,
            last_sector: 1,
            vob_id: 1,
            cell_id: 1,
        }],
        vob.len(),
        Some(vec![Extent { lba: 10, bytes: vob.len() as u64 }]),
    );
    let mut reader = MemSectorReader::new(10, vob);
    let mut out = Vec::new();
    let err = scan_res
        .copy_title(1, &mut reader, &mut out, None, &NullSink, &CancelToken::new())
        .unwrap_err();
    assert!(matches!(err, Error::Protected { .. }));
    assert!(out.is_empty());
}

/// A disc that is pulled out after so many reads. `says` is whether the drive tells that, or only fails.
struct PulledOut {
    disc: MemSectorReader,
    reads_left: u32,
    says: bool,
}

impl SectorReader for PulledOut {
    fn sector_count(&self) -> u64 {
        self.disc.sector_count()
    }
    fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
        if self.reads_left == 0 {
            return Err(if self.says { Error::NoDisc } else { Error::Other("SG_IO host error".into()) });
        }
        self.reads_left -= 1;
        self.disc.read_sectors(lba, buf)
    }
}

#[test]
fn a_disc_that_is_taken_out_is_not_padded_to_the_end() {
    let mut vob = make_nav_pack(0, 90_000, 180_000, 0, 3, 0, 0, 0, 0).to_vec();
    for n in 0..299 {
        vob.extend_from_slice(&make_video_pack(10_000 + n * 1_000, 90_000, None, 0x01, false));
    }
    let base_lba = 100;
    let cell = SynthCell {
        block_mode: 0,
        block_type: 0,
        interleaved: false,
        stc_discontinuity: false,
        bcd_time: [0, 0, 1, 0xC0],
        first_sector: 0,
        first_ilvu_end_sector: 0,
        last_sector: 299,
        vob_id: 1,
        cell_id: 1,
    };
    let scan = build_single_title_scan(vec![cell], vob.len(), Some(vec![Extent { lba: base_lba, bytes: vob.len() as u64 }]));
    for says in [true, false] {
        let mut reader = PulledOut { disc: MemSectorReader::new(base_lba, vob.clone()), reads_left: 2, says };
        let result = scan.copy_title(1, &mut reader, &mut Vec::new(), None, &|_: Event| {}, &CancelToken::new());
        assert!(matches!(result, Err(Error::NoDisc)), "{result:?}");
    }
}

#[test]
fn bad_sectors_retry_recover_and_pad() {
    let mut vob = Vec::new();
    vob.extend_from_slice(&make_nav_pack(0, 90_000, 180_000, 0, 3, 0, 0, 0, 0));
    vob.extend_from_slice(&make_video_pack(10_000, 90_000, None, 0x01, false));
    vob.extend_from_slice(&make_video_pack(20_000, 110_000, None, 0x02, false));
    vob.extend_from_slice(&make_video_pack(30_000, 130_000, None, 0x03, false));

    let base_lba = 100u64;
    let scan_res = build_single_title_scan(
        vec![SynthCell {
            block_mode: 0,
            block_type: 0,
            interleaved: false,
            stc_discontinuity: false,
            bcd_time: [0, 0, 1, 0xC0],
            first_sector: 0,
            first_ilvu_end_sector: 0,
            last_sector: 3,
            vob_id: 1,
            cell_id: 1,
        }],
        vob.len(),
        Some(vec![Extent { lba: base_lba, bytes: vob.len() as u64 }]),
    );

    let mut reader = MemSectorReader::new(base_lba, vob);
    // Sector 101 fails batch + first single try, then recovers on retry!
    reader.fail_counts.insert(base_lba + 1, 2);
    // Sector 102 is permanently unreadable -> replaced by padding pack!
    reader.fail_counts.insert(base_lba + 2, u32::MAX);

    let issues: Arc<Mutex<Vec<(u64, bool)>>> = Arc::new(Mutex::new(Vec::new()));
    let issues_c = Arc::clone(&issues);
    let sink = move |e: Event| {
        if let Event::SectorIssue { lba, recovered, .. } = e {
            issues_c.lock().unwrap().push((lba, recovered));
        }
    };

    let mut out = Vec::new();
    let stats = scan_res
        .copy_title(1, &mut reader, &mut out, None, &sink, &CancelToken::new())
        .expect("copy completes with padding for bad sector");

    assert_eq!(stats.recovered_sectors, 1);
    assert_eq!(stats.bad_sectors, 1);
    assert_eq!(stats.padding_packs, 1);
    assert_eq!(out.len(), 3 * SECTOR);
    // Middle output sector is a valid MPEG-2 padding pack (00 00 01 BE 07 EC).
    let pad = &out[SECTOR..2 * SECTOR];
    assert_eq!(&pad[0..4], &[0x00, 0x00, 0x01, 0xBA]);
    assert_eq!(&pad[14..20], &[0x00, 0x00, 0x01, 0xBE, 0x07, 0xEC]);
    assert_eq!(&make_padding_pack(0, 0)[14..20], &[0x00, 0x00, 0x01, 0xBE, 0x07, 0xEC]);

    assert_eq!(*issues.lock().unwrap(), vec![(base_lba + 1, true), (base_lba + 2, false)]);
}

#[test]
fn vobsub_writer_handles_multi_pack_spu_and_cell_join_timestamps() {
    let dir = std::env::temp_dir().join(format!("mrr_dvd_vobsub_test_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let idx_path = dir.join("out.idx");
    let sub_path = dir.join("out.sub");

    // Multi-pack SPU (declared size = 2500 bytes, split across 2 packs) in Cell 1 at +1.0s,
    // plus a second SPU in Cell 2 (clock reset) at +0.5s into Cell 2 (= +2.5s on output clock).
    let mut spu1_part1 = vec![0u8; 1800];
    spu1_part1[0..2].copy_from_slice(&2500u16.to_be_bytes());
    spu1_part1[2..4].copy_from_slice(&2400u16.to_be_bytes());
    let spu1_part2 = vec![0xAAu8; 700];

    let mut spu2 = vec![0u8; 32];
    spu2[0..2].copy_from_slice(&32u16.to_be_bytes());
    spu2[2..4].copy_from_slice(&16u16.to_be_bytes());

    let mut vob = Vec::new();
    // Cell 1: duration 2.0s (vobu_s_ptm=90_000, vobu_e_ptm=270_000)
    vob.extend_from_slice(&make_nav_pack(80_000, 90_000, 270_000, 0, 2, 0, 0, 0, 0));
    vob.extend_from_slice(&make_subpicture_pack(170_000, 0x20, Some(180_000), &spu1_part1));
    vob.extend_from_slice(&make_subpicture_pack(175_000, 0x20, None, &spu1_part2));
    // Cell 2: clock reset (vobu_s_ptm=10_000, vobu_e_ptm=190_000), SPU at 55_000 (+0.5s -> 2.5s total)
    vob.extend_from_slice(&make_nav_pack(0, 10_000, 190_000, 3, 1, 0, 0, 0, 0));
    vob.extend_from_slice(&make_subpicture_pack(45_000, 0x20, Some(55_000), &spu2));

    let scan_res = build_single_title_scan(
        vec![
            SynthCell {
                block_mode: 0,
                block_type: 0,
                interleaved: false,
                stc_discontinuity: false,
                bcd_time: [0, 0, 2, 0xC0],
                first_sector: 0,
                first_ilvu_end_sector: 0,
                last_sector: 2,
                vob_id: 1,
                cell_id: 1,
            },
            SynthCell {
                block_mode: 0,
                block_type: 0,
                interleaved: false,
                stc_discontinuity: true,
                bcd_time: [0, 0, 2, 0xC0],
                first_sector: 3,
                first_ilvu_end_sector: 0,
                last_sector: 4,
                vob_id: 2,
                cell_id: 1,
            },
        ],
        vob.len(),
        Some(vec![Extent { lba: 0, bytes: vob.len() as u64 }]),
    );

    let mut reader = MemSectorReader::new(0, vob);
    let mut out = Vec::new();
    let mut writer = VobSubWriter::new(&idx_path, &sub_path).unwrap();
    scan_res
        .copy_title(
            1,
            &mut reader,
            &mut out,
            Some(&mut writer as &mut dyn SubtitleSink),
            &NullSink,
            &CancelToken::new(),
        )
        .expect("copy with VobSubWriter succeeds");

    assert_eq!(writer.entry_count(), 2);
    let idx = std::fs::read_to_string(&idx_path).unwrap();
    let sub = std::fs::read(&sub_path).unwrap();
    assert_eq!(sub.len(), 3 * SECTOR);
    assert!(idx.starts_with("# VobSub index file, v7"));
    assert!(idx.contains("size: 720x480"));
    assert!(idx.contains("id: en, index: 0"));
    assert!(idx.contains("timestamp: 00:00:01:000, filepos: 000000000"));
    assert!(idx.contains("timestamp: 00:00:02:500, filepos: 000001000"));
    assert_eq!(format_vobsub_time(90_000 * 3661 + 45_000), "01:01:01:500");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn folder_reader_spans_multiple_vob_files() {
    let mut vob1 = Vec::new();
    vob1.extend_from_slice(&make_nav_pack(0, 90_000, 180_000, 0, 1, 0, 0, 0, 0));
    vob1.extend_from_slice(&make_video_pack(0, 90_000, None, 0xAA, false));

    let mut vob2 = Vec::new();
    vob2.extend_from_slice(&make_video_pack(45_000, 135_000, None, 0xBB, false));

    let vmgi = build_vmgi(
        1,
        &[SynthTitleSrp { multi_pgc: false, nr_of_angles: 1, nr_of_ptts: 1, vts_nr: 1, vts_ttn: 1 }],
    );
    let vtsi = build_vtsi(&SynthVtsi {
        video_b0: 0x4C,
        video_b1: 0x00,
        audio_attrs: vec![],
        subp_attrs: vec![],
        ptts: vec![vec![(1, 1)]],
        pgcs: vec![SynthPgc {
            entry_id: 0x81,
            next_pgc_nr: 0,
            audio_control: [0; 8],
            subp_control: [0; 32],
            palette: [0; 16],
            program_map: vec![1],
            cells: vec![SynthCell {
                block_mode: 0,
                block_type: 0,
                interleaved: false,
                stc_discontinuity: false,
                bcd_time: [0, 0, 1, 0xC0],
                first_sector: 0,
                first_ilvu_end_sector: 0,
                last_sector: 2, // crosses from VTS_01_1.VOB (2 sectors) into VTS_01_2.VOB (1 sector)
                vob_id: 1,
                cell_id: 1,
            }],
        }],
    });

    let mut fs = MemFs::new();
    fs.insert("VIDEO_TS/VIDEO_TS.IFO", vmgi.clone(), None);
    fs.insert("VIDEO_TS/VTS_01_0.IFO", vtsi.clone(), None);
    fs.insert("VIDEO_TS/VTS_01_1.VOB", vob1.clone(), None);
    fs.insert("VIDEO_TS/VTS_01_2.VOB", vob2.clone(), None);

    let scan_res = scan(&mut fs).expect("folder scan succeeds");
    let mut reader = folder_reader(Box::new(fs), &scan_res).expect("folder_reader builds");
    let mut out = Vec::new();
    scan_res
        .copy_title(1, &mut *reader, &mut out, None, &NullSink, &CancelToken::new())
        .expect("folder copy spans VOB_1 and VOB_2");
    assert_eq!(out.len(), 2 * SECTOR);
    assert_eq!(out[28], 0xAA);
    assert_eq!(out[SECTOR + 28], 0xBB);
}

#[test]
fn cancellation_stops_copy_cleanly() {
    let mut vob = Vec::new();
    vob.extend_from_slice(&make_nav_pack(0, 90_000, 180_000, 0, 1, 0, 0, 0, 0));
    vob.extend_from_slice(&make_video_pack(0, 90_000, None, 0x01, false));
    let scan_res = build_single_title_scan(
        vec![SynthCell {
            block_mode: 0,
            block_type: 0,
            interleaved: false,
            stc_discontinuity: false,
            bcd_time: [0, 0, 1, 0xC0],
            first_sector: 0,
            first_ilvu_end_sector: 0,
            last_sector: 1,
            vob_id: 1,
            cell_id: 1,
        }],
        vob.len(),
        Some(vec![Extent { lba: 0, bytes: vob.len() as u64 }]),
    );
    let cancel = CancelToken::new();
    cancel.cancel();
    let mut reader = MemSectorReader::new(0, vob);
    let mut out = Vec::new();
    let err = scan_res
        .copy_title(1, &mut reader, &mut out, None, &NullSink, &cancel)
        .unwrap_err();
    assert!(matches!(err, Error::Cancelled));
}

#[test]
fn css_helpers_are_sane() {
    assert!(!crate::css::library_candidates().is_empty());
    assert!(!crate::css::css_install_hint().is_empty());
    let _ = crate::css_available();
}

/// Append a PGC command table (`PGC_CMDT`) and cell command numbers onto a single-PGC VTSI built
/// by `build_vtsi`.
fn attach_pgc_commands(
    vtsi: Vec<u8>,
    pre_commands: &[[u8; 8]],
    cell_commands: &[[u8; 8]],
    cell_cmd_nrs: &[u8],
) -> Vec<u8> {
    attach_all_pgc_commands(vtsi, pre_commands, &[], cell_commands, cell_cmd_nrs)
}

fn attach_all_pgc_commands(
    mut vtsi: Vec<u8>,
    pre_commands: &[[u8; 8]],
    post_commands: &[[u8; 8]],
    cell_commands: &[[u8; 8]],
    cell_cmd_nrs: &[u8],
) -> Vec<u8> {
    let pgcit_base = 2 * SECTOR;
    let pgc_rel = u32::from_be_bytes(vtsi[pgcit_base + 12..pgcit_base + 16].try_into().unwrap()) as usize;
    let pgc_off = pgcit_base + pgc_rel;
    let cell_pb_off = u16::from_be_bytes(vtsi[pgc_off + 0xE8..pgc_off + 0xEA].try_into().unwrap()) as usize;
    for (idx, &cmd_nr) in cell_cmd_nrs.iter().enumerate() {
        vtsi[pgc_off + cell_pb_off + idx * 24 + 3] = cmd_nr;
    }

    let cmdt_len = 8 + (pre_commands.len() + post_commands.len() + cell_commands.len()) * 8;
    let cmd_rel = vtsi.len() - pgc_off;
    vtsi.resize(vtsi.len() + cmdt_len, 0);
    let cmd_off = pgc_off + cmd_rel;
    vtsi[pgc_off + 0xE4..pgc_off + 0xE6].copy_from_slice(&(cmd_rel as u16).to_be_bytes());
    vtsi[cmd_off..cmd_off + 2].copy_from_slice(&(pre_commands.len() as u16).to_be_bytes());
    vtsi[cmd_off + 2..cmd_off + 4].copy_from_slice(&(post_commands.len() as u16).to_be_bytes());
    vtsi[cmd_off + 4..cmd_off + 6].copy_from_slice(&(cell_commands.len() as u16).to_be_bytes());
    vtsi[cmd_off + 6..cmd_off + 8].copy_from_slice(&((cmdt_len - 1) as u16).to_be_bytes());
    let mut cur = cmd_off + 8;
    for cmd in pre_commands.iter().chain(post_commands) {
        vtsi[cur..cur + 8].copy_from_slice(cmd);
        cur += 8;
    }
    for cmd in cell_commands {
        vtsi[cur..cur + 8].copy_from_slice(cmd);
        cur += 8;
    }
    let pgcit_last = (vtsi.len() - pgcit_base - 1) as u32;
    vtsi[pgcit_base + 4..pgcit_base + 8].copy_from_slice(&pgcit_last.to_be_bytes());
    vtsi
}

#[test]
fn ripguard_cell_commands_skip_decoy_cells_and_drop_zero_sectors() {
    // Reproduces Disney RipGuard / ARccOS layout (e.g. Pirates of the Caribbean: Dead Man's Chest):
    // - Cell 1 (sectors 0..=1) has cell_cmd=1 (`LinkCN 3`), jumping straight over Cell 2.
    // - Cell 2 (sectors 2..=5) is an unplayed decoy cell (even with bogus/zeroed data).
    // - Cell 3 (sectors 6..=8) is the real movie (with one stray all-zero sector dropped cleanly),
    //   and has cell_cmd=2 (`LinkTailPGC`), skipping trailing decoy Cell 4 (which even points past VOB end).
    let mut vob = Vec::new();
    // Cell 1 (sectors 0..=1): NAV + 1 video pack (marker 0x11)
    vob.extend_from_slice(&make_nav_pack(0, 90_000, 135_000, 0, 1, 0, 0, 0, 0));
    vob.extend_from_slice(&make_video_pack(10_000, 90_000, None, 0x11, false));
    // Cell 2 (sectors 2..=5): unplayed RipGuard decoy (marker 0xEE — must NOT appear in output!)
    vob.extend_from_slice(&make_nav_pack(0, 90_000, 900_000, 2, 3, 0, 0, 0, 0));
    vob.extend_from_slice(&[0u8; SECTOR]);
    vob.extend_from_slice(&make_video_pack(10_000, 500_000, None, 0xEE, false));
    vob.extend_from_slice(&make_video_pack(20_000, 800_000, None, 0xEE, false));
    // Cell 3 (sectors 6..=8): real movie — NAV + valid video pack (0x22) + stray all-zero dummy sector
    vob.extend_from_slice(&make_nav_pack(0, 90_000, 180_000, 6, 2, 0, 0, 0, 0));
    vob.extend_from_slice(&make_video_pack(10_000, 90_000, None, 0x22, false));
    vob.extend_from_slice(&[0u8; SECTOR]);

    let vmgi = build_vmgi(
        1,
        &[SynthTitleSrp {
            multi_pgc: false,
            nr_of_angles: 1,
            nr_of_ptts: 2,
            vts_nr: 1,
            vts_ttn: 1,
        }],
    );
    let cells = vec![
        SynthCell {
            block_mode: 0,
            block_type: 0,
            interleaved: false,
            stc_discontinuity: true,
            bcd_time: [0, 0, 0, 0xD5], // 00:00:00.15
            first_sector: 0,
            first_ilvu_end_sector: 0,
            last_sector: 1,
            vob_id: 1,
            cell_id: 1,
        },
        SynthCell {
            block_mode: 0,
            block_type: 0,
            interleaved: false,
            stc_discontinuity: true,
            bcd_time: [0, 0, 0, 0xD5],
            first_sector: 2,
            first_ilvu_end_sector: 0,
            last_sector: 5,
            vob_id: 2,
            cell_id: 1,
        },
        SynthCell {
            block_mode: 0,
            block_type: 0,
            interleaved: false,
            stc_discontinuity: true,
            bcd_time: [0, 0, 5, 0xC0], // 00:00:05.00
            first_sector: 6,
            first_ilvu_end_sector: 0,
            last_sector: 8,
            vob_id: 3,
            cell_id: 1,
        },
        // Trailing decoy cell pointing past the end of the VOB — skipped by LinkTailPGC!
        SynthCell {
            block_mode: 0,
            block_type: 0,
            interleaved: false,
            stc_discontinuity: true,
            bcd_time: [0, 0, 1, 0xC0],
            first_sector: 9999,
            first_ilvu_end_sector: 0,
            last_sector: 10050,
            vob_id: 4,
            cell_id: 1,
        },
    ];
    let vtsi = build_vtsi(&SynthVtsi {
        video_b0: 0x4C,
        video_b1: 0x00,
        audio_attrs: vec![],
        subp_attrs: vec![],
        ptts: vec![vec![(1, 1), (1, 2)]],
        pgcs: vec![SynthPgc {
            entry_id: 0x81,
            next_pgc_nr: 0,
            audio_control: [0; 8],
            subp_control: [0; 32],
            palette: [0; 16],
            program_map: vec![1, 3],
            cells,
        }],
    });
    // cell_cmd[1] = LinkCN 3 (20 07 00 00 00 00 00 03), cell_cmd[2] = LinkTailPGC (20 01 00 00 00 00 00 0d)
    let vtsi = attach_pgc_commands(
        vtsi,
        &[],
        &[
            [0x20, 0x07, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03],
            [0x20, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0D],
        ],
        &[1, 0, 2, 0],
    );

    let mut fs = MemFs::new();
    fs.insert("VIDEO_TS/VIDEO_TS.IFO", vmgi, None);
    fs.insert("VIDEO_TS/VTS_01_0.IFO", vtsi, None);
    fs.insert("VIDEO_TS/VTS_01_1.VOB", vec![0u8; vob.len()], Some(vec![Extent { lba: 0, bytes: vob.len() as u64 }]));

    let scan_res = scan(&mut fs).expect("scan succeeds despite out-of-range skipped trailing decoy");
    assert_eq!(scan_res.titles.len(), 1);
    assert_eq!(scan_res.titles[0].segments, "1/1,3/1");
    assert_eq!(scan_res.titles[0].chapters.len(), 2);

    let mut reader = MemSectorReader::new(0, vob);
    let mut out = Vec::new();
    let told = Mutex::new(String::new());
    let sink = |event: Event| {
        if let Event::Log { message, .. } = event {
            told.lock().unwrap().push_str(&message);
        }
    };
    let stats = scan_res
        .copy_title(1, &mut reader, &mut out, None, &sink, &CancelToken::new())
        .expect("copy succeeds");
    assert_eq!(stats.dropped_sectors, 1);
    assert!(told.lock().unwrap().contains("1/2, 1/4"), "{told:?}");
    // Only the 2 real video packs (0x11 from Cell 1 and 0x22 from Cell 3) — Cell 2 and zero sector dropped!
    assert_eq!(out.len(), 2 * SECTOR);
    assert_eq!(out[28], 0x11);
    assert_eq!(out[SECTOR + 28], 0x22);
}

#[test]
fn pre_command_linkcn_skips_leading_decoy_and_backward_link_does_not_loop() {
    let mut vob = Vec::new();
    // Cell 1 (sectors 0..=1): leading decoy skipped by pre-command LinkCN 2
    vob.extend_from_slice(&make_nav_pack(0, 90_000, 135_000, 0, 1, 0, 0, 0, 0));
    vob.extend_from_slice(&make_video_pack(10_000, 90_000, None, 0xAA, false));
    // Cell 2 (sectors 2..=3): real cell with a backward LinkCN 1 (menu loop — must NOT loop!)
    vob.extend_from_slice(&make_nav_pack(0, 90_000, 180_000, 2, 1, 0, 0, 0, 0));
    vob.extend_from_slice(&make_video_pack(10_000, 90_000, None, 0x55, false));

    let vmgi = build_vmgi(
        1,
        &[SynthTitleSrp {
            multi_pgc: false,
            nr_of_angles: 1,
            nr_of_ptts: 1,
            vts_nr: 1,
            vts_ttn: 1,
        }],
    );
    let cells = vec![
        SynthCell {
            block_mode: 0,
            block_type: 0,
            interleaved: false,
            stc_discontinuity: true,
            bcd_time: [0, 0, 0, 0xD5],
            first_sector: 0,
            first_ilvu_end_sector: 0,
            last_sector: 1,
            vob_id: 1,
            cell_id: 1,
        },
        SynthCell {
            block_mode: 0,
            block_type: 0,
            interleaved: false,
            stc_discontinuity: true,
            bcd_time: [0, 0, 3, 0xC0],
            first_sector: 2,
            first_ilvu_end_sector: 0,
            last_sector: 3,
            vob_id: 2,
            cell_id: 1,
        },
    ];
    let vtsi = build_vtsi(&SynthVtsi {
        video_b0: 0x4C,
        video_b1: 0x00,
        audio_attrs: vec![],
        subp_attrs: vec![],
        ptts: vec![vec![(1, 1)]],
        pgcs: vec![SynthPgc {
            entry_id: 0x81,
            next_pgc_nr: 0,
            audio_control: [0; 8],
            subp_control: [0; 32],
            palette: [0; 16],
            program_map: vec![2],
            cells,
        }],
    });
    // pre[1] = Set GPRM1 = 1 (benign), pre[2] = LinkCN 2; cell_cmd[1] = LinkCN 1 (backward, ignored)
    let vtsi = attach_pgc_commands(
        vtsi,
        &[
            [0x71, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00],
            [0x20, 0x07, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02],
        ],
        &[[0x20, 0x07, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01]],
        &[0, 1],
    );

    let mut fs = MemFs::new();
    fs.insert("VIDEO_TS/VIDEO_TS.IFO", vmgi, None);
    fs.insert("VIDEO_TS/VTS_01_0.IFO", vtsi, None);
    fs.insert("VIDEO_TS/VTS_01_1.VOB", vec![0u8; vob.len()], Some(vec![Extent { lba: 0, bytes: vob.len() as u64 }]));

    let scan_res = scan(&mut fs).expect("scan succeeds");
    assert_eq!(scan_res.titles[0].segments, "2/1");

    let mut reader = MemSectorReader::new(0, vob);
    let mut out = Vec::new();
    scan_res
        .copy_title(1, &mut reader, &mut out, None, &NullSink, &CancelToken::new())
        .expect("copy succeeds");
    assert_eq!(out.len(), SECTOR);
    assert_eq!(out[28], 0x55);
}

const LINK_CELL_3: [u8; 8] = [0x20, 0x07, 0, 0, 0, 0, 0, 3];
const LINK_TAIL: [u8; 8] = [0x20, 0x01, 0, 0, 0, 0, 0, 0x0D];

/// One PGC of cells with one sector and program each, used by one title per entry of `ptts`.
/// Returns each title's segments and chapter count.
fn plan_with_commands(cells: u8, ptts: Vec<Vec<(u16, u16)>>, pre: &[[u8; 8]], post: &[[u8; 8]], cell_commands: &[[u8; 8]], cell_cmd_nrs: &[u8]) -> Vec<(String, usize)> {
    let srps: Vec<SynthTitleSrp> = (1..=ptts.len())
        .map(|n| SynthTitleSrp { multi_pgc: false, nr_of_angles: 1, nr_of_ptts: ptts[n - 1].len() as u16, vts_nr: 1, vts_ttn: n as u8 })
        .collect();
    let synth = (0..cells).map(|n| SynthCell {
        block_mode: 0,
        block_type: 0,
        interleaved: false,
        stc_discontinuity: true,
        bcd_time: [0, 0x40, 0, 0xC0],
        first_sector: u32::from(n),
        first_ilvu_end_sector: 0,
        last_sector: u32::from(n),
        vob_id: 1,
        cell_id: n + 1,
    });
    let vtsi = build_vtsi(&SynthVtsi {
        video_b0: 0x4C,
        video_b1: 0x00,
        audio_attrs: vec![],
        subp_attrs: vec![],
        ptts,
        pgcs: vec![SynthPgc {
            entry_id: 0x81,
            next_pgc_nr: 0,
            audio_control: [0; 8],
            subp_control: [0; 32],
            palette: [0; 16],
            program_map: (1..=cells).collect(),
            cells: synth.collect(),
        }],
    });
    let bytes = usize::from(cells) * SECTOR;
    let mut fs = MemFs::new();
    fs.insert("VIDEO_TS/VIDEO_TS.IFO", build_vmgi(1, &srps), None);
    fs.insert("VIDEO_TS/VTS_01_0.IFO", attach_all_pgc_commands(vtsi, pre, post, cell_commands, cell_cmd_nrs), None);
    fs.insert("VIDEO_TS/VTS_01_1.VOB", vec![0u8; bytes], Some(vec![Extent { lba: 0, bytes: bytes as u64 }]));
    scan(&mut fs).unwrap().titles.into_iter().map(|t| (t.segments, t.chapters.len())).collect()
}

#[test]
fn episodes_that_end_with_a_link_to_the_menu_are_all_kept() {
    let all = "1/1,1/2,1/3";
    let one_title = plan_with_commands(3, vec![vec![(1, 1), (1, 2), (1, 3)]], &[], &[], &[LINK_TAIL], &[1, 1, 1]);
    assert_eq!(one_title, [(all.to_owned(), 3)]);
    // Three titles share the PGC, each with its own episode as a chapter.
    let three = plan_with_commands(3, vec![vec![(1, 1)], vec![(1, 2)], vec![(1, 3)]], &[], &[], &[LINK_TAIL], &[1, 1, 1]);
    assert_eq!(three.len(), 3);
    assert!(three.iter().all(|(segments, _)| segments == all), "{three:?}");
}

#[test]
fn a_cell_stays_if_anything_can_lead_to_it() {
    let segments = |pre: &[[u8; 8]], post: &[[u8; 8]], command: [u8; 8]| plan_with_commands(4, vec![vec![(1, 1)]], pre, post, &[command, LINK_TAIL], &[1, 0, 2, 0]).remove(0).0;
    // Cell 1 always jumps to 3, which ends: 2 and 4 are decoys.
    assert_eq!(segments(&[], &[], LINK_CELL_3), "1/1,1/3");
    // The same jump, but only if a register is equal to something.
    let sometimes = [0x20, 0xA7, 0, 1, 0, 1, 0, 3];
    assert_eq!(segments(&[], &[], sometimes), "1/1,1/2,1/3");
    // Compare types that end with a sub-instruction are conditions as well.
    let compare_then_tail = [0x80, 0x20, 0, 1, 0, 1, 0, 0x0D];
    assert_eq!(segments(&[], &[], compare_then_tail), "1/1,1/2,1/3");
    // "Play all" goes on from the post-commands.
    assert_eq!(segments(&[], &[[0x20, 0xA7, 0, 1, 0, 1, 0, 4]], LINK_CELL_3), "1/1,1/3,1/4");
    // Pre-commands that jump only sometimes add a way in.
    assert_eq!(segments(&[[0x20, 0xA7, 0, 1, 0, 1, 0, 2]], &[], LINK_CELL_3), "1/1,1/2,1/3");
}

fn build_single_title_scan(
    cells: Vec<SynthCell>,
    vob_bytes: usize,
    extents: Option<Vec<Extent>>,
) -> DvdScan {
    let nr_angles = cells.iter().filter(|c| c.block_type == 1).count().max(1) as u8;
    let vmgi = build_vmgi(
        1,
        &[SynthTitleSrp {
            multi_pgc: false,
            nr_of_angles: nr_angles,
            nr_of_ptts: 1,
            vts_nr: 1,
            vts_ttn: 1,
        }],
    );
    let mut subp_ctrl = [0u32; 32];
    subp_ctrl[0] = 0x8000_0000;
    let mut palette = [0u32; 16];
    palette[0] = 0x0010_8080;
    palette[1] = 0x00EB_8080;

    let vtsi = build_vtsi(&SynthVtsi {
        video_b0: 0x4C,
        video_b1: 0x00,
        audio_attrs: vec![],
        subp_attrs: vec![[0x01, 0, b'e', b'n', 0, 1]],
        ptts: vec![vec![(1, 1)]],
        pgcs: vec![SynthPgc {
            entry_id: 0x81,
            next_pgc_nr: 0,
            audio_control: [0; 8],
            subp_control: subp_ctrl,
            palette,
            program_map: vec![1],
            cells,
        }],
    });

    let mut fs = MemFs::new();
    fs.insert("VIDEO_TS/VIDEO_TS.IFO", vmgi, None);
    fs.insert("VIDEO_TS/VTS_01_0.IFO", vtsi, None);
    fs.insert("VIDEO_TS/VTS_01_1.VOB", vec![0u8; vob_bytes], extents);
    scan(&mut fs).expect("synthetic scan succeeds")
}
