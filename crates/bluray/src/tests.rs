use crate::clpi::{self, parse_clpi};
use crate::crypto::{ALIGNED_UNIT, ClipSource, PACKET_188, PACKET_192, PlainClips, is_encrypted};
use crate::index::{ObjectType, parse_index};
use crate::meta::parse_bdmt_xml;
use crate::mpls::{ConnectionCondition, MarkType, parse_mpls};
use crate::ts::{
    PAT_PID, PMT_PID, PTS_MASK, PmtStream, build_pmt_section, decode_pcr_base, decode_pes_ts,
    encode_pcr_base, encode_pes_ts, mpeg2_crc32, pts_diff,
};
use crate::scan;
use mrr_core::{
    CancelToken, DirEntry, DiscFs, Error, Event, Extent, NullSink, ReadSeek, Result, StreamKind,
};
use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::sync::{Arc, Mutex};
use std::time::Duration;

// ---------------------------------------------------------------------------
// Synthetic binary builders
// ---------------------------------------------------------------------------

fn build_index_bdmv(version: &[u8; 4], video_format: u8, frame_rate: u8, dr_type: u8) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(b"INDX");
    buf.extend_from_slice(version);
    // indexes_start_addr: header(40) + AppInfo(4 + 34 = 38) = 78
    buf.extend_from_slice(&78u32.to_be_bytes());
    buf.extend_from_slice(&0u32.to_be_bytes()); // ext_start
    buf.extend_from_slice(&[0u8; 24]); // reserved

    // AppInfoBDMV (34 bytes)
    buf.extend_from_slice(&34u32.to_be_bytes());
    buf.push(0x20 | (dr_type & 0x0F)); // 3D exist + dynamic range type
    buf.push((video_format << 4) | (frame_rate & 0x0F));
    buf.extend_from_slice(&[0u8; 32]);

    // Indexes section: FirstPlayback(12) + TopMenu(12) + count(2) + 2 titles(24) = 50
    buf.extend_from_slice(&50u32.to_be_bytes());
    // FirstPlayback: HDMV id_ref = 0
    let mut fp = [0u8; 12];
    fp[0] = 1 << 6;
    buf.extend_from_slice(&fp);
    // TopMenu: HDMV id_ref = 1
    let mut tm = [0u8; 12];
    tm[0] = 1 << 6;
    tm[7] = 1;
    buf.extend_from_slice(&tm);
    buf.extend_from_slice(&2u16.to_be_bytes());
    // Title 1: HDMV id_ref = 5
    let mut t1 = [0u8; 12];
    t1[0] = 1 << 6;
    t1[7] = 5;
    buf.extend_from_slice(&t1);
    // Title 2: BD-J "00001"
    let mut t2 = [0u8; 12];
    t2[0] = 2 << 6;
    t2[6..11].copy_from_slice(b"00001");
    buf.extend_from_slice(&t2);
    buf
}

struct SynStream {
    pid: u16,
    coding_type: u8,
    format: u8,
    rate: u8,
    lang: [u8; 3],
    char_code: u8,
    dynamic_range: u8,
    color_space: u8,
    cr_flag: bool,
    hdr_plus: bool,
}

impl SynStream {
    fn video(pid: u16, coding_type: u8, format: u8, rate: u8) -> Self {
        Self {
            pid,
            coding_type,
            format,
            rate,
            lang: [0; 3],
            char_code: 0,
            dynamic_range: 0,
            color_space: 0,
            cr_flag: false,
            hdr_plus: false,
        }
    }
    fn hevc(
        pid: u16,
        format: u8,
        rate: u8,
        dynamic_range: u8,
        color_space: u8,
        hdr_plus: bool,
    ) -> Self {
        Self {
            pid,
            coding_type: 0x24,
            format,
            rate,
            lang: [0; 3],
            char_code: 0,
            dynamic_range,
            color_space,
            cr_flag: true,
            hdr_plus,
        }
    }
    fn audio(pid: u16, coding_type: u8, format: u8, rate: u8, lang: [u8; 3]) -> Self {
        Self {
            pid,
            coding_type,
            format,
            rate,
            lang,
            char_code: 0,
            dynamic_range: 0,
            color_space: 0,
            cr_flag: false,
            hdr_plus: false,
        }
    }
    fn pgs(pid: u16, lang: [u8; 3]) -> Self {
        Self {
            pid,
            coding_type: 0x90,
            format: 0,
            rate: 0,
            lang,
            char_code: 0,
            dynamic_range: 0,
            color_space: 0,
            cr_flag: false,
            hdr_plus: false,
        }
    }
    fn textst(pid: u16, lang: [u8; 3]) -> Self {
        Self {
            pid,
            coding_type: 0x92,
            format: 0,
            rate: 0,
            lang,
            char_code: 1, // UTF-8
            dynamic_range: 0,
            color_space: 0,
            cr_flag: false,
            hdr_plus: false,
        }
    }
}

fn encode_stn_stream(s: &SynStream, out: &mut Vec<u8>) {
    // Stream entry (len 9)
    out.push(9);
    out.push(1); // stream_type = PlayItem
    out.extend_from_slice(&s.pid.to_be_bytes());
    out.extend_from_slice(&[0u8; 6]);

    // Stream attributes (len 5)
    out.push(5);
    out.push(s.coding_type);
    match s.coding_type {
        0x24 => {
            out.push((s.format << 4) | (s.rate & 0x0F));
            out.push((s.dynamic_range << 4) | (s.color_space & 0x0F));
            let flags = (u8::from(s.cr_flag) << 7) | (u8::from(s.hdr_plus) << 6);
            out.push(flags);
            out.push(0);
        }
        0x01 | 0x02 | 0x1B | 0x20 | 0xEA => {
            out.push((s.format << 4) | (s.rate & 0x0F));
            out.extend_from_slice(&[0u8; 3]);
        }
        0x80..=0x86 | 0xA1 | 0xA2 | 0x03 | 0x04 => {
            out.push((s.format << 4) | (s.rate & 0x0F));
            out.extend_from_slice(&s.lang);
        }
        0x90 | 0x91 => {
            out.extend_from_slice(&s.lang);
            out.push(0);
        }
        0x92 => {
            out.push(s.char_code);
            out.extend_from_slice(&s.lang);
        }
        _ => out.extend_from_slice(&[0u8; 4]),
    }
}

struct SynPlayItem<'a> {
    clip_id: &'a [u8; 5],
    conn: u8,
    in_time: u32,
    out_time: u32,
    extra_angles: &'a [&'a [u8; 5]],
    video: &'a [SynStream],
    audio: &'a [SynStream],
    pg: &'a [SynStream],
    sec_audio: &'a [SynStream],
    sec_video: &'a [SynStream],
    dv: &'a [SynStream],
}

fn build_mpls(
    version: &[u8; 4],
    items: &[SynPlayItem<'_>],
    marks: &[(u8, u16, u32)],
) -> Vec<u8> {
    // Build AppInfoPlayList body (14 bytes)
    let mut app_info = vec![0u8; 14];
    app_info[1] = 1; // sequential

    // Build PlayList body
    let mut pl_body = Vec::new();
    pl_body.extend_from_slice(&0u16.to_be_bytes());
    pl_body.extend_from_slice(&(items.len() as u16).to_be_bytes());
    pl_body.extend_from_slice(&0u16.to_be_bytes()); // sub_paths

    for it in items {
        let mut ib = Vec::new();
        ib.extend_from_slice(it.clip_id);
        ib.extend_from_slice(b"M2TS");
        let is_ma = !it.extra_angles.is_empty();
        let flags: u16 = ((u16::from(is_ma)) << 4) | u16::from(it.conn & 0x0F);
        ib.extend_from_slice(&flags.to_be_bytes());
        ib.push(0); // stc_id
        ib.extend_from_slice(&it.in_time.to_be_bytes());
        ib.extend_from_slice(&it.out_time.to_be_bytes());
        ib.extend_from_slice(&[0u8; 9]); // UO mask + flags
        ib.push(0); // still_mode
        ib.extend_from_slice(&0u16.to_be_bytes()); // still_time

        if is_ma {
            ib.push((1 + it.extra_angles.len()) as u8);
            ib.push(0x01); // seamless angle change
            for a in it.extra_angles {
                ib.extend_from_slice(*a);
                ib.extend_from_slice(b"M2TS");
                ib.push(0);
            }
        }

        // STN table
        let mut stn = Vec::new();
        stn.extend_from_slice(&0u16.to_be_bytes()); // reserved
        stn.push(it.video.len() as u8);
        stn.push(it.audio.len() as u8);
        stn.push(it.pg.len() as u8);
        stn.push(0); // ig
        stn.push(it.sec_audio.len() as u8);
        stn.push(it.sec_video.len() as u8);
        stn.push(0); // pip_pg
        stn.push(it.dv.len() as u8);
        stn.extend_from_slice(&[0u8; 4]); // reserved

        for s in it.video {
            encode_stn_stream(s, &mut stn);
        }
        for s in it.audio {
            encode_stn_stream(s, &mut stn);
        }
        for s in it.pg {
            encode_stn_stream(s, &mut stn);
        }
        for s in it.sec_audio {
            encode_stn_stream(s, &mut stn);
            // 1 primary audio ref + 1 byte alignment pad (odd count)
            stn.push(1);
            stn.push(0);
            stn.push(1);
            stn.push(0);
        }
        for s in it.sec_video {
            encode_stn_stream(s, &mut stn);
            // 2 sec audio refs (even -> no pad)
            stn.push(2);
            stn.push(0);
            stn.push(1);
            stn.push(2);
            // 1 pip pg ref (odd -> 1 byte pad)
            stn.push(1);
            stn.push(0);
            stn.push(1);
            stn.push(0);
        }
        for s in it.dv {
            encode_stn_stream(s, &mut stn);
        }

        ib.extend_from_slice(&(stn.len() as u16).to_be_bytes());
        ib.extend_from_slice(&stn);

        pl_body.extend_from_slice(&(ib.len() as u16).to_be_bytes());
        pl_body.extend_from_slice(&ib);
    }

    // Build PlayListMark body
    let mut mark_body = Vec::new();
    mark_body.extend_from_slice(&(marks.len() as u16).to_be_bytes());
    for &(mtype, item_id, ts) in marks {
        mark_body.push(0);
        mark_body.push(mtype);
        mark_body.extend_from_slice(&item_id.to_be_bytes());
        mark_body.extend_from_slice(&ts.to_be_bytes());
        mark_body.extend_from_slice(&0xFFFFu16.to_be_bytes());
        mark_body.extend_from_slice(&0u32.to_be_bytes());
    }

    let playlist_start = 40 + 4 + app_info.len();
    let mark_start = playlist_start + 4 + pl_body.len();

    let mut out = Vec::new();
    out.extend_from_slice(b"MPLS");
    out.extend_from_slice(version);
    out.extend_from_slice(&(playlist_start as u32).to_be_bytes());
    out.extend_from_slice(&(mark_start as u32).to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&[0u8; 20]);

    out.extend_from_slice(&(app_info.len() as u32).to_be_bytes());
    out.extend_from_slice(&app_info);

    out.extend_from_slice(&(pl_body.len() as u32).to_be_bytes());
    out.extend_from_slice(&pl_body);

    out.extend_from_slice(&(mark_body.len() as u32).to_be_bytes());
    out.extend_from_slice(&mark_body);

    out
}

fn build_clpi(
    version: &[u8; 4],
    num_packets: u32,
    pcr_pid: u16,
    stc_start: u32,
    stc_end: u32,
    ep_pid: u16,
    ep_points: &[(u32, u32)], // (pts_45k, spn)
) -> Vec<u8> {
    // ClipInfo body (16 bytes minimum)
    let mut clip_info = Vec::new();
    clip_info.extend_from_slice(&0u16.to_be_bytes());
    clip_info.push(1); // AV stream
    clip_info.push(1); // movie
    clip_info.extend_from_slice(&0u32.to_be_bytes());
    clip_info.extend_from_slice(&4_000_000u32.to_be_bytes());
    clip_info.extend_from_slice(&num_packets.to_be_bytes());

    // SequenceInfo body
    let mut seq = Vec::new();
    seq.push(0); // reserved
    seq.push(1); // 1 ATC
    seq.extend_from_slice(&0u32.to_be_bytes()); // spn_atc_start
    seq.push(1); // 1 STC
    seq.push(0); // offset_stc_id
    seq.extend_from_slice(&pcr_pid.to_be_bytes());
    seq.extend_from_slice(&0u32.to_be_bytes()); // spn_stc_start
    seq.extend_from_slice(&stc_start.to_be_bytes());
    seq.extend_from_slice(&stc_end.to_be_bytes());

    // ProgramInfo body (1 HEVC stream with 16:9 aspect + HDR10 + BT.2020)
    let mut prog = Vec::new();
    prog.push(0); // reserved
    prog.push(1); // 1 program sequence
    prog.extend_from_slice(&0u32.to_be_bytes()); // spn_start
    prog.extend_from_slice(&0x0100u16.to_be_bytes()); // pmt pid
    prog.push(1); // 1 stream
    prog.push(0); // groups
    prog.extend_from_slice(&ep_pid.to_be_bytes());
    prog.push(5); // info_len
    prog.push(0x24); // HEVC
    prog.push((8 << 4) | 1); // 2160p, 23.976
    prog.push((3 << 4) | 0x01); // 16:9, cr_flag = 1
    prog.push((1 << 4) | 2); // HDR10, BT.2020
    prog.push(0x00); // hdr_plus = 0

    // CPI / EP Map body
    let mut cpi = Vec::new();
    cpi.push(0); // reserved
    cpi.push(1); // cpi_type = EP_map
    // ep_map starts at byte 2 of `cpi`
    cpi.push(0); // reserved
    cpi.push(if ep_points.is_empty() { 0 } else { 1 }); // num_pids
    if !ep_points.is_empty() {
        // Group points by coarse key `(pts >> 18, spn & !0x1FFFF)`.
        let mut coarse: Vec<(u32, u16, u32)> = Vec::new();
        let mut fine: Vec<(u16, u32)> = Vec::new();
        for &(pts, spn) in ep_points {
            let pts_hi = ((pts >> 18) & 0x3FFF) as u16;
            let pts_lo = ((pts >> 7) & 0x07FF) as u16;
            let spn_hi = spn & !0x0001_FFFF;
            let spn_lo = spn & 0x0001_FFFF;
            let need_new_coarse = coarse.last().is_none_or(|&(_, c_pts, c_spn)| {
                c_pts != pts_hi || (c_spn & !0x0001_FFFF) != spn_hi
            });
            if need_new_coarse {
                coarse.push((fine.len() as u32, pts_hi, spn));
            }
            fine.push((pts_lo, spn_lo));
        }

        let num_c = coarse.len();
        let num_f = fine.len();
        // Header entry (12 bytes); table starts right after header (offset 2 + 12 = 14 from ep_map)
        cpi.extend_from_slice(&ep_pid.to_be_bytes());
        let b0 = 0u8;
        let b1 = (1u8 << 2) | (((num_c >> 14) & 0x03) as u8);
        let b2 = ((num_c >> 6) & 0xFF) as u8;
        let b3 = (((num_c & 0x3F) << 2) | ((num_f >> 16) & 0x03)) as u8;
        let b4 = ((num_f >> 8) & 0xFF) as u8;
        let b5 = (num_f & 0xFF) as u8;
        cpi.extend_from_slice(&[b0, b1, b2, b3, b4, b5]);
        cpi.extend_from_slice(&14u32.to_be_bytes()); // rel addr from ep_map

        // Table: fine_rel_addr(4) + coarse(8 * num_c) + fine(4 * num_f)
        let fine_rel = (4 + 8 * num_c) as u32;
        cpi.extend_from_slice(&fine_rel.to_be_bytes());
        for &(ref_id, pts_hi, spn) in &coarse {
            let w0 = (ref_id << 14) | u32::from(pts_hi & 0x3FFF);
            cpi.extend_from_slice(&w0.to_be_bytes());
            cpi.extend_from_slice(&spn.to_be_bytes());
        }
        for &(pts_lo, spn_lo) in &fine {
            let w = (u32::from(pts_lo & 0x07FF) << 17) | (spn_lo & 0x0001_FFFF);
            cpi.extend_from_slice(&w.to_be_bytes());
        }
    }

    let seq_addr = 40 + 4 + clip_info.len();
    let prog_addr = seq_addr + 4 + seq.len();
    let cpi_addr = prog_addr + 4 + prog.len();

    let mut out = Vec::new();
    out.extend_from_slice(b"HDMV");
    out.extend_from_slice(version);
    out.extend_from_slice(&(seq_addr as u32).to_be_bytes());
    out.extend_from_slice(&(prog_addr as u32).to_be_bytes());
    out.extend_from_slice(&(cpi_addr as u32).to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&[0u8; 12]);

    out.extend_from_slice(&(clip_info.len() as u32).to_be_bytes());
    out.extend_from_slice(&clip_info);
    out.extend_from_slice(&(seq.len() as u32).to_be_bytes());
    out.extend_from_slice(&seq);
    out.extend_from_slice(&(prog.len() as u32).to_be_bytes());
    out.extend_from_slice(&prog);
    out.extend_from_slice(&(cpi.len() as u32).to_be_bytes());
    out.extend_from_slice(&cpi);
    out
}

/// Build a 192-byte BDAV packet with a PES header carrying PTS (and optional DTS).
fn make_pes_pkt192(
    pid: u16,
    cc: u8,
    stream_id: u8,
    pts: u64,
    dts: Option<u64>,
    payload_marker: u8,
) -> [u8; PACKET_192] {
    let mut pkt = [0u8; PACKET_192];
    let ts = &mut pkt[4..192];
    ts[0] = 0x47;
    ts[1] = 0x40 | ((pid >> 8) as u8 & 0x1F); // PUSI = 1
    ts[2] = (pid & 0xFF) as u8;
    ts[3] = 0x10 | (cc & 0x0F); // payload only

    // PES header at offset 4
    ts[4] = 0x00;
    ts[5] = 0x00;
    ts[6] = 0x01;
    ts[7] = stream_id;
    ts[10] = 0x80; // marker bits
    if let Some(d) = dts {
        ts[11] = 0xC0; // PTS + DTS
        ts[12] = 10;
        encode_pes_ts(&mut ts[13..18], 0x30, pts);
        encode_pes_ts(&mut ts[18..23], 0x10, d);
        ts[23] = payload_marker;
    } else {
        ts[11] = 0x80; // PTS only
        ts[12] = 5;
        encode_pes_ts(&mut ts[13..18], 0x20, pts);
        ts[18] = payload_marker;
    }
    pkt
}

/// Build a 192-byte BDAV continuation packet (PUSI = 0).
fn make_cont_pkt192(pid: u16, cc: u8, payload_marker: u8) -> [u8; PACKET_192] {
    let mut pkt = [0u8; PACKET_192];
    let ts = &mut pkt[4..192];
    ts[0] = 0x47;
    ts[1] = (pid >> 8) as u8 & 0x1F; // PUSI = 0
    ts[2] = (pid & 0xFF) as u8;
    ts[3] = 0x10 | (cc & 0x0F);
    ts[4] = payload_marker;
    pkt
}

/// Build a 192-byte BDAV PCR-only adaptation-field packet (with optional discontinuity flag).
fn make_pcr_pkt192(pid: u16, cc: u8, pcr_base: u64, discontinuity: bool) -> [u8; PACKET_192] {
    let mut pkt = [0xFFu8; PACKET_192];
    pkt[0..4].fill(0); // unencrypted TP_extra_header
    let ts = &mut pkt[4..192];
    ts[0] = 0x47;
    ts[1] = (pid >> 8) as u8 & 0x1F;
    ts[2] = (pid & 0xFF) as u8;
    ts[3] = 0x20 | (cc & 0x0F); // adaptation field only
    ts[4] = 183; // fills rest of packet
    ts[5] = 0x10 | if discontinuity { 0x80 } else { 0x00 };
    ts[10] = 0x7E;
    ts[11] = 0x00;
    encode_pcr_base(&mut ts[6..12], pcr_base);
    pkt
}

// ---------------------------------------------------------------------------
// In-memory DiscFs + ClipSource for tests
// ---------------------------------------------------------------------------

#[derive(Default)]
struct MemFs {
    files: HashMap<String, (Vec<u8>, Option<Vec<Extent>>)>,
}

impl MemFs {
    fn insert(&mut self, path: &str, data: Vec<u8>, extents: Option<Vec<Extent>>) {
        self.files.insert(path.to_ascii_uppercase(), (data, extents));
    }
}

impl DiscFs for MemFs {
    fn volume_label(&self) -> String {
        "TEST_BD".to_owned()
    }
    fn list(&mut self, dir: &str) -> Result<Vec<DirEntry>> {
        let prefix = dir.trim_matches('/').to_ascii_uppercase();
        let prefix_slash = if prefix.is_empty() {
            String::new()
        } else {
            format!("{prefix}/")
        };
        let mut out = Vec::new();
        for (k, (data, _)) in &self.files {
            if let Some(rest) = k.strip_prefix(&prefix_slash)
                && !rest.contains('/')
            {
                out.push(DirEntry {
                    name: rest.to_owned(),
                    is_dir: false,
                    size: data.len() as u64,
                });
            }
        }
        if out.is_empty() {
            return Err(Error::NotFound(dir.to_owned()));
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }
    fn size(&mut self, path: &str) -> Result<u64> {
        self.files
            .get(&path.trim_matches('/').to_ascii_uppercase())
            .map(|(d, _)| d.len() as u64)
            .ok_or_else(|| Error::NotFound(path.to_owned()))
    }
    fn open(&mut self, path: &str) -> Result<Box<dyn ReadSeek>> {
        let data = self
            .files
            .get(&path.trim_matches('/').to_ascii_uppercase())
            .map(|(d, _)| d.clone())
            .ok_or_else(|| Error::NotFound(path.to_owned()))?;
        Ok(Box::new(Cursor::new(data)))
    }
    fn extents(&mut self, path: &str) -> Result<Option<Vec<Extent>>> {
        let ext = self
            .files
            .get(&path.trim_matches('/').to_ascii_uppercase())
            .map(|(_, e)| e.clone())
            .ok_or_else(|| Error::NotFound(path.to_owned()))?;
        Ok(ext)
    }
}

struct MemClips(HashMap<String, Vec<u8>>);

impl ClipSource for MemClips {
    fn open_clip(&mut self, name: &str) -> Result<Box<dyn Read + Send>> {
        let data = self
            .0
            .get(name)
            .cloned()
            .ok_or_else(|| Error::NotFound(name.to_owned()))?;
        Ok(Box::new(Cursor::new(data)))
    }
}

// ---------------------------------------------------------------------------
// Parser unit tests
// ---------------------------------------------------------------------------

#[test]
fn parse_index_versions_and_truncated() {
    let bd = parse_index(&build_index_bdmv(b"0200", 6, 1, 0)).unwrap();
    assert!(!bd.is_uhd());
    assert_eq!(bd.version, "0200");
    assert_eq!(bd.app_info.video_format, 6);
    assert_eq!(bd.app_info.frame_rate, 1);
    assert_eq!(bd.titles.len(), 2);
    assert_eq!(bd.titles[0].object_type, ObjectType::Hdmv);
    assert_eq!(bd.titles[0].id_ref, 5);
    assert_eq!(bd.titles[1].object_type, ObjectType::Bdj);
    assert_eq!(bd.titles[1].bdj_name, "00001");

    let uhd = parse_index(&build_index_bdmv(b"0300", 8, 1, 1)).unwrap();
    assert!(uhd.is_uhd());
    assert_eq!(uhd.app_info.initial_dynamic_range_type, 1);

    let v1 = parse_index(&build_index_bdmv(b"0100", 4, 4, 0)).unwrap();
    assert!(!v1.is_uhd());

    // Bad magic / version / truncated files must give Error::Malformed, never panic.
    assert!(matches!(parse_index(b"NOPE0200"), Err(Error::Malformed(_))));
    assert!(matches!(
        parse_index(&build_index_bdmv(b"0999", 6, 1, 0)),
        Err(Error::Malformed(_))
    ));
    let full = build_index_bdmv(b"0300", 8, 1, 1);
    for cut in [0, 3, 8, 39, 45, 80, 100] {
        let res = parse_index(&full[..cut]);
        assert!(res.is_err(), "expected error for truncated index len {cut}");
    }
}

#[test]
fn parse_bdmt_metadata_variants() {
    let xml = br#"<?xml version="1.0" encoding="utf-8"?>
<disclib xmlns="urn:BDA:bdmv;disclib">
  <di:discinfo xmlns:di="urn:BDA:bdmv;discinfo">
    <di:title>
      <di:name>Blade Runner &amp; Friends &#x27;82</di:name>
    </di:title>
  </di:discinfo>
</disclib>"#;
    assert_eq!(
        parse_bdmt_xml(xml).as_deref(),
        Some("Blade Runner & Friends '82")
    );

    // UTF-16BE with BOM and no namespace prefix
    let s = "<disclib><title><name>Spirited Away</name></title></disclib>";
    let mut utf16 = vec![0xFE, 0xFF];
    for u in s.encode_utf16() {
        utf16.extend_from_slice(&u.to_be_bytes());
    }
    assert_eq!(parse_bdmt_xml(&utf16).as_deref(), Some("Spirited Away"));

    // Malformed / missing title does not panic.
    assert_eq!(parse_bdmt_xml(b"<broken><title><name>unterminated"), None);
    assert_eq!(parse_bdmt_xml(b""), None);
}

#[test]
fn parse_mpls_uhd_angles_secondary_and_truncation() {
    let video = [SynStream::hevc(0x1011, 8, 1, 1, 2, true)]; // 2160p HDR10+ BT.2020
    let dv = [SynStream::hevc(0x1015, 6, 1, 2, 2, false)];
    let audio = [
        SynStream::audio(0x1100, 0x83, 6, 1, *b"eng"), // TrueHD
        SynStream::audio(0x1101, 0x86, 6, 4, *b"jpn"), // DTS-HD MA 96kHz
    ];
    let pg = [
        SynStream::pgs(0x1200, *b"eng"),
        SynStream::textst(0x1800, *b"fra"),
    ];
    let sec_audio = [SynStream::audio(0x1A00, 0xA1, 3, 1, *b"eng")];
    let sec_video = [SynStream::video(0x1B00, 0x1B, 3, 1)];

    let extra = [b"00056"];
    let raw = build_mpls(
        b"0300",
        &[
            SynPlayItem {
                clip_id: b"00055",
                conn: 1,
                in_time: 45_000,
                out_time: 45_000 * 11, // 10s
                extra_angles: &extra,
                video: &video,
                audio: &audio,
                pg: &pg,
                sec_audio: &sec_audio,
                sec_video: &sec_video,
                dv: &dv,
            },
            SynPlayItem {
                clip_id: b"00057",
                conn: 5,
                in_time: 90_000,
                out_time: 90_000 + 45_000 * 5, // 5s
                extra_angles: &[],
                video: &video,
                audio: &audio,
                pg: &pg,
                sec_audio: &[],
                sec_video: &[],
                dv: &[],
            },
        ],
        &[
            (1, 0, 45_000),            // ch 0 @ 0s
            (1, 0, 45_000 * 6),        // ch 1 @ 5s
            (2, 0, 45_000 * 8),        // link mark (not a chapter)
            (1, 1, 90_000 + 45_000),   // ch 2 @ 11s
        ],
    );

    let pl = parse_mpls(&raw).unwrap();
    assert_eq!(pl.version, "0300");
    assert_eq!(pl.play_items.len(), 2);
    assert_eq!(pl.angle_count(), 2);
    assert_eq!(pl.play_items[0].connection_condition, ConnectionCondition::NonSeamless);
    assert_eq!(
        pl.play_items[1].connection_condition,
        ConnectionCondition::SeamlessDifferentStc
    );
    assert_eq!(pl.play_items[0].extra_angles[0].clip_id, "00056");
    assert_eq!(pl.play_items[0].stn.primary_video[0].dynamic_range_type, 1);
    assert_eq!(pl.play_items[0].stn.primary_video[0].color_space, 2);
    assert!(pl.play_items[0].stn.primary_video[0].hdr_plus_flag);
    assert_eq!(pl.play_items[0].stn.secondary_audio.len(), 1);
    assert_eq!(pl.play_items[0].stn.secondary_video.len(), 1);
    assert_eq!(pl.play_items[0].stn.dv.len(), 1);
    assert_eq!(pl.play_items[0].stn.pg[1].lang, "fre"); // ISO 639-2/B
    assert_eq!(pl.marks.len(), 4);
    assert_eq!(pl.marks[2].mark_type, MarkType::Link);
    assert!(!pl.is_looping());

    // Truncated MPLS must never panic.
    for cut in [0, 4, 15, 42, 60, raw.len() / 2, raw.len() - 1] {
        assert!(parse_mpls(&raw[..cut]).is_err());
    }
}

#[test]
fn parse_clpi_ep_map_lookup_and_truncation() {
    // 3 EP points spanning coarse bucket boundary (> 131072 packets and > 2^18 ticks)
    let pts0 = 45_000u32 & !0x7F;
    let pts1 = (45_000u32 * 10) & !0x7F;
    let pts2 = (45_000u32 * 25) & !0x7F;
    let raw = build_clpi(
        b"0300",
        300_000,
        0x1001,
        45_000,
        45_000 * 30,
        0x1011,
        &[(pts0, 0), (pts1, 50_000), (pts2, 200_000)],
    );

    let clpi = parse_clpi(&raw).unwrap();
    assert_eq!(clpi.version, "0300");
    assert_eq!(clpi.clip.num_source_packets, 300_000);
    assert_eq!(clpi.pcr_pid(0), Some(0x1001));
    let ps = clpi.program_stream(0x1011).unwrap();
    assert_eq!(ps.aspect, 3);
    assert_eq!(ps.dynamic_range_type, 1);
    assert_eq!(ps.color_space, 2);

    assert_eq!(clpi.ep_map.lookup_spn(Some(0x1011), pts0), Some(0));
    assert_eq!(clpi.ep_map.lookup_spn(Some(0x1011), pts1 + 500), Some(50_000));
    assert_eq!(clpi.ep_map.lookup_spn(Some(0x1011), pts2 + 100), Some(200_000));
    assert_eq!(
        clpi.ep_map.lookup_spn_range(Some(0x1011), pts1, pts2, 300_000),
        Some((50_000, 200_000))
    );

    // Truncated CLPI must never panic.
    for cut in [0, 4, 20, 44, raw.len() / 2, raw.len() - 1] {
        assert!(clpi::parse_clpi(&raw[..cut]).is_err());
    }
}

#[test]
fn scan_drops_looping_playlists_and_computes_bytes_and_regions() {
    let mut fs = MemFs::default();
    fs.insert("BDMV/index.bdmv", build_index_bdmv(b"0300", 8, 1, 1), None);
    fs.insert(
        "BDMV/META/DL/bdmt_jpn.xml",
        b"<disclib><title><name>Japanese Title</name></title></disclib>".to_vec(),
        None,
    );
    fs.insert(
        "BDMV/META/DL/bdmt_eng.xml",
        b"<disclib><di:title><di:name>Dune</di:name></di:title></disclib>".to_vec(),
        None,
    );

    // Main playlist 00800.mpls: plays middle half of 00055 (spn 1000..3000)
    let video = [SynStream::hevc(0x1011, 8, 1, 1, 2, false)];
    let audio = [
        SynStream::audio(0x1100, 0x80, 6, 1, *b"eng"), // LPCM
        SynStream::audio(0x1101, 0x85, 6, 1, *b"deu"), // DTS-HD HRA -> "ger"
    ];
    let pg = [SynStream::pgs(0x1200, *b"spa")];
    let t_start = (45_000u32 * 5) & !0x7F;
    let t_end = (45_000u32 * 15) & !0x7F;
    let mpls_main = build_mpls(
        b"0300",
        &[SynPlayItem {
            clip_id: b"00055",
            conn: 1,
            in_time: t_start,
            out_time: t_end,
            extra_angles: &[],
            video: &video,
            audio: &audio,
            pg: &pg,
            sec_audio: &[],
            sec_video: &[],
            dv: &[],
        }],
        &[(1, 0, t_start), (1, 0, t_start + 45_000 * 4)],
    );
    fs.insert("BDMV/PLAYLIST/00800.mpls", mpls_main, None);

    // Looping decoy playlist 00001.mpls: loops 00055 ten times -> must be dropped.
    let loop_items: Vec<SynPlayItem<'_>> = (0..10)
        .map(|_| SynPlayItem {
            clip_id: b"00055",
            conn: 1,
            in_time: t_start,
            out_time: t_end,
            extra_angles: &[],
            video: &video,
            audio: &[],
            pg: &[],
            sec_audio: &[],
            sec_video: &[],
            dv: &[],
        })
        .collect();
    fs.insert(
        "BDMV/PLAYLIST/00001.mpls",
        build_mpls(b"0300", &loop_items, &[]),
        None,
    );

    // Clip 00055: 4000 packets = 768,000 bytes (375 sectors at LBA 10_000)
    let clpi_55 = build_clpi(
        b"0300",
        4000,
        0x1001,
        0,
        45_000 * 20,
        0x1011,
        &[(0, 0), (t_start, 1000), (t_end, 3000)],
    );
    fs.insert("BDMV/CLIPINF/00055.clpi", clpi_55, None);
    fs.insert(
        "BDMV/STREAM/00055.m2ts",
        vec![0u8; 4000 * PACKET_192],
        Some(vec![Extent {
            lba: 10_000,
            bytes: (4000 * PACKET_192) as u64,
        }]),
    );

    let bd = scan(&mut fs).unwrap();
    assert!(bd.uhd);
    assert_eq!(bd.meta_title.as_deref(), Some("Dune"));
    assert_eq!(bd.titles.len(), 1, "looping playlist should be dropped");

    let t = &bd.titles[0];
    assert_eq!(t.id, 800);
    assert_eq!(t.origin, "00800.mpls");
    assert_eq!(t.segments, "00055");
    assert_eq!(t.chapters.len(), 2);
    assert_eq!(t.chapters[0], Duration::ZERO);
    assert_eq!(t.chapters[1], Duration::from_secs(4));
    // Played range is packets 1000..3000 = 2000 * 192 = 384,000 bytes.
    assert_eq!(t.bytes, 2000 * PACKET_192 as u64);
    assert!(!t.regions.is_empty());
    // Byte 1000*192 = 192_000 -> sector offset 93; byte 3000*192 = 576_000 -> ceil 282 sectors.
    assert_eq!(t.regions[0].0, 10_093);
    assert_eq!(t.regions[0].1, 10_282);

    // Verify codec names and ISO 639-2 languages.
    assert_eq!(t.streams[0].kind, StreamKind::Video);
    assert_eq!(t.streams[0].codec, "HEVC");
    assert_eq!(t.streams[0].width, 3840);
    assert_eq!(t.streams[0].height, 2160);
    assert_eq!(t.streams[0].hdr, "HDR10");
    assert_eq!(t.streams[0].aspect, "16:9");
    assert_eq!(t.streams[1].codec, "LPCM");
    assert_eq!(t.streams[1].language, "eng");
    assert_eq!(t.streams[2].codec, "DTS-HD HRA");
    assert_eq!(t.streams[2].language, "ger");
    assert_eq!(t.streams[3].codec, "PGS");
    assert_eq!(t.streams[3].language, "spa");
}

// ---------------------------------------------------------------------------
// TS remuxer, timestamp continuity, 33-bit wrap, PMT, and encryption tests
// ---------------------------------------------------------------------------

#[test]
fn copy_title_timestamp_continuity_trimming_cc_and_pid_filtering() {
    let mut fs = MemFs::default();
    fs.insert("BDMV/index.bdmv", build_index_bdmv(b"0200", 6, 1, 0), None);

    let video = [SynStream::video(0x1011, 0x1B, 6, 1)]; // H.264
    let audio = [SynStream::audio(0x1100, 0x81, 6, 1, *b"eng")]; // AC-3

    // Item 0: clip 00001, [10s .. 12s) in 45 kHz -> [900_000 .. 1_080_000) in 90 kHz
    // Item 1: clip 00002, [50s .. 52s) in 45 kHz -> [4_500_000 .. 4_680_000) in 90 kHz
    // Expected continuous output clock:
    //   Item 0: [900_000 .. 1_080_000)
    //   Item 1: [1_080_000 .. 1_260_000)
    let mpls = build_mpls(
        b"0200",
        &[
            SynPlayItem {
                clip_id: b"00001",
                conn: 1,
                in_time: 45_000 * 10,
                out_time: 45_000 * 12,
                extra_angles: &[],
                video: &video,
                audio: &audio,
                pg: &[],
                sec_audio: &[],
                sec_video: &[],
                dv: &[],
            },
            SynPlayItem {
                clip_id: b"00002",
                conn: 5,
                in_time: 45_000 * 50,
                out_time: 45_000 * 52,
                extra_angles: &[],
                video: &video,
                audio: &audio,
                pg: &[],
                sec_audio: &[],
                sec_video: &[],
                dv: &[],
            },
        ],
        &[],
    );
    fs.insert("BDMV/PLAYLIST/00010.mpls", mpls, None);
    fs.insert(
        "BDMV/CLIPINF/00001.clpi",
        build_clpi(b"0200", 10, 0x1001, 0, 45_000 * 20, 0x1011, &[]),
        None,
    );
    fs.insert(
        "BDMV/CLIPINF/00002.clpi",
        build_clpi(b"0200", 10, 0x1001, 0, 45_000 * 60, 0x1011, &[]),
        None,
    );

    // Clip 1 packets:
    // - unwanted PID 0x1234 (must be dropped)
    // - video before in_time (pts 800_000 -> dropped) + continuation (dropped)
    // - PCR at 900_000 with discontinuity=true (kept, discontinuity cleared)
    // - video at pts 900_000, dts 896_250 (kept) + continuation (kept)
    // - audio at pts 990_000 (kept)
    // - video at out_time 1_080_000 (dropped, half-open)
    let mut clip1 = Vec::new();
    clip1.extend_from_slice(&make_pes_pkt192(0x1234, 0, 0xE0, 900_000, None, 0xAA));
    clip1.extend_from_slice(&make_pes_pkt192(0x1011, 5, 0xE0, 800_000, None, 0x01));
    clip1.extend_from_slice(&make_cont_pkt192(0x1011, 6, 0x02));
    clip1.extend_from_slice(&make_pcr_pkt192(0x1001, 7, 900_000, true));
    clip1.extend_from_slice(&make_pes_pkt192(0x1011, 9, 0xE0, 900_000, Some(896_250), 0x10));
    clip1.extend_from_slice(&make_cont_pkt192(0x1011, 10, 0x11));
    clip1.extend_from_slice(&make_pes_pkt192(0x1100, 3, 0xBD, 990_000, None, 0x20));
    clip1.extend_from_slice(&make_pes_pkt192(0x1011, 11, 0xE0, 1_080_000, None, 0x99));

    // Clip 2 packets (clock starts at 4_500_000 -> shifted to 1_080_000):
    let mut clip2 = Vec::new();
    clip2.extend_from_slice(&make_pcr_pkt192(0x1001, 2, 4_500_000, true));
    clip2.extend_from_slice(&make_pes_pkt192(
        0x1011,
        15,
        0xE0,
        4_500_000,
        Some(4_496_250),
        0x30,
    ));
    clip2.extend_from_slice(&make_pes_pkt192(0x1100, 8, 0xBD, 4_590_000, None, 0x40));

    fs.insert(
        "BDMV/STREAM/00001.m2ts",
        clip1.clone(),
        Some(vec![Extent {
            lba: 500,
            bytes: clip1.len() as u64,
        }]),
    );
    fs.insert(
        "BDMV/STREAM/00002.m2ts",
        clip2.clone(),
        Some(vec![Extent {
            lba: 600,
            bytes: clip2.len() as u64,
        }]),
    );

    let bd = scan(&mut fs).unwrap();
    let mut clips = MemClips(HashMap::from([
        ("00001".to_owned(), clip1),
        ("00002".to_owned(), clip2),
    ]));
    let mut out = Vec::new();
    let events = Arc::new(Mutex::new(Vec::new()));
    let events_ref = Arc::clone(&events);
    let sink = move |ev: Event| events_ref.lock().unwrap().push(ev);

    let stats = bd
        .copy_title(10, &mut clips, &mut out, &sink, &CancelToken::new())
        .unwrap();

    assert_eq!(stats.clips_copied, 2);
    assert_eq!(out.len() % PACKET_188, 0);
    assert_eq!(stats.bytes_written, out.len() as u64);

    // Inspect every output 188-byte packet.
    let mut video_pts = Vec::new();
    let mut video_dts = Vec::new();
    let mut audio_pts = Vec::new();
    let mut pcrs = Vec::new();
    let mut last_cc: HashMap<u16, u8> = HashMap::new();
    let mut saw_pat = false;
    let mut saw_pmt = false;

    for pkt in out.as_chunks::<PACKET_188>().0 {
        assert_eq!(pkt[0], 0x47);
        let pid = (u16::from(pkt[1] & 0x1F) << 8) | u16::from(pkt[2]);
        assert_ne!(pid, 0x1234, "unreferenced PID must be dropped");

        let pusi = (pkt[1] & 0x40) != 0;
        let afc = (pkt[3] >> 4) & 0x03;
        let cc = pkt[3] & 0x0F;
        let has_payload = afc == 1 || afc == 3;
        if has_payload {
            if let Some(&prev) = last_cc.get(&pid) {
                assert_eq!(cc, (prev + 1) & 0x0F, "CC gap on PID 0x{pid:04x}");
            } else {
                assert_eq!(cc, 0, "first payload CC must be 0 on PID 0x{pid:04x}");
            }
            last_cc.insert(pid, cc);
        } else if let Some(&prev) = last_cc.get(&pid) {
            assert_eq!(cc, prev, "adaptation-only packet must not increment CC");
        }

        if pid == PAT_PID {
            saw_pat = true;
        } else if pid == PMT_PID {
            saw_pmt = true;
        } else if pid == 0x1001 && afc == 2 {
            assert_eq!(pkt[5] & 0x80, 0, "discontinuity_indicator must be cleared");
            pcrs.push(decode_pcr_base(&pkt[6..12]));
        } else if pusi && has_payload {
            let pts = decode_pes_ts(&pkt[13..18]);
            if pid == 0x1011 {
                video_pts.push(pts);
                if (pkt[11] & 0xC0) == 0xC0 {
                    video_dts.push(decode_pes_ts(&pkt[18..23]));
                }
            } else if pid == 0x1100 {
                audio_pts.push(pts);
            }
        }
    }

    assert!(saw_pat && saw_pmt);
    assert_eq!(pcrs, vec![900_000, 1_080_000]);
    assert_eq!(video_pts, vec![900_000, 1_080_000]);
    assert_eq!(video_dts, vec![896_250, 1_076_250]);
    assert_eq!(audio_pts, vec![990_000, 1_170_000]);
    assert!(!events.lock().unwrap().is_empty());
}

#[test]
fn copy_title_33bit_timestamp_wrap_across_item_and_join() {
    let mut fs = MemFs::default();
    fs.insert("BDMV/index.bdmv", build_index_bdmv(b"0200", 6, 1, 0), None);
    let video = [SynStream::video(0x1011, 0x1B, 6, 1)];

    // Item 0 wraps across 2^32 (45 kHz) / 2^33 (90 kHz):
    //   in_time  = 0xFFFF_F000 (45 kHz) -> in_90k  = 0x1_FFFF_E000
    //   out_time = 0x0000_1000 (45 kHz) -> out_90k = 0x0000_2000
    //   dur_90k  = 0x4000 (16384 ticks)
    // Item 1 starts at 45 kHz 0x0001_0000 (90 kHz 0x0002_0000), dur 0x2000 (90 kHz):
    //   output timeline continues seamlessly at 0x0000_2000 .. 0x0000_4000!
    let mpls = build_mpls(
        b"0200",
        &[
            SynPlayItem {
                clip_id: b"00001",
                conn: 1,
                in_time: 0xFFFF_F000,
                out_time: 0x0000_1000,
                extra_angles: &[],
                video: &video,
                audio: &[],
                pg: &[],
                sec_audio: &[],
                sec_video: &[],
                dv: &[],
            },
            SynPlayItem {
                clip_id: b"00002",
                conn: 5,
                in_time: 0x0001_0000,
                out_time: 0x0001_1000,
                extra_angles: &[],
                video: &video,
                audio: &[],
                pg: &[],
                sec_audio: &[],
                sec_video: &[],
                dv: &[],
            },
        ],
        &[],
    );
    fs.insert("BDMV/PLAYLIST/00001.mpls", mpls, None);

    let mut clip1 = Vec::new();
    // Before wrap: 0x1_FFFF_F000 (inside)
    clip1.extend_from_slice(&make_pes_pkt192(0x1011, 0, 0xE0, 0x1_FFFF_F000, None, 1));
    // Just after wrap: 0x0000_0800 (inside)
    clip1.extend_from_slice(&make_pes_pkt192(0x1011, 1, 0xE0, 0x0000_0800, None, 2));
    // At out_90k: 0x0000_2000 (excluded)
    clip1.extend_from_slice(&make_pes_pkt192(0x1011, 2, 0xE0, 0x0000_2000, None, 3));

    let mut clip2 = Vec::new();
    // At item 1's in_90k = 0x0002_0000 -> must rewrite to 0x0000_2000!
    clip2.extend_from_slice(&make_pes_pkt192(0x1011, 0, 0xE0, 0x0002_0000, None, 4));
    clip2.extend_from_slice(&make_pes_pkt192(0x1011, 1, 0xE0, 0x0002_1000, None, 5));

    let bd = scan(&mut fs).unwrap();
    let mut clips = MemClips(HashMap::from([
        ("00001".to_owned(), clip1),
        ("00002".to_owned(), clip2),
    ]));
    let mut out = Vec::new();
    bd.copy_title(1, &mut clips, &mut out, &NullSink, &CancelToken::new())
        .unwrap();

    let mut pts_list = Vec::new();
    for pkt in out.as_chunks::<PACKET_188>().0 {
        let pid = (u16::from(pkt[1] & 0x1F) << 8) | u16::from(pkt[2]);
        if pid == 0x1011 && (pkt[1] & 0x40) != 0 {
            pts_list.push(decode_pes_ts(&pkt[13..18]));
        }
    }
    assert_eq!(
        pts_list,
        vec![0x1_FFFF_F000, 0x0000_0800, 0x0000_2000, 0x0000_3000]
    );
    // Every consecutive pair moves forward in 33-bit modular time.
    for w in pts_list.windows(2) {
        assert!(pts_diff(w[1], w[0]) > 0);
        assert!(w[0] <= PTS_MASK && w[1] <= PTS_MASK);
    }
}

#[test]
fn pmt_contains_hdmv_registration_codec_descriptors_language_and_valid_crc() {
    let streams = vec![
        PmtStream {
            pid: 0x1011,
            coding_type: 0x24, // HEVC
            lang: [0; 3],
        },
        PmtStream {
            pid: 0x1100,
            coding_type: 0x83, // TrueHD
            lang: *b"eng",
        },
        PmtStream {
            pid: 0x1101,
            coding_type: 0x86, // DTS-HD MA
            lang: *b"jpn",
        },
        PmtStream {
            pid: 0x1200,
            coding_type: 0x90, // PGS
            lang: *b"eng",
        },
    ];
    let sec = build_pmt_section(0x1001, &streams);

    assert_eq!(sec[0], 0x02); // table_id = PMT
    // CRC over the whole section including its appended CRC must equal 0 in MPEG-2 CRC-32.
    assert_eq!(mpeg2_crc32(&sec), 0);

    // Program-level HDMV registration descriptor present right after program_info_length.
    let prog_info_len = ((usize::from(sec[10] & 0x0F)) << 8) | usize::from(sec[11]);
    assert_eq!(&sec[12..12 + prog_info_len], &[0x05, 0x04, b'H', b'D', b'M', b'V']);

    // Walk ES entries and verify stream types, PIDs, registration & language descriptors.
    let mut pos = 12 + prog_info_len;
    let end = sec.len() - 4;
    let mut parsed = Vec::new();
    while pos + 5 <= end {
        let stype = sec[pos];
        let pid = ((u16::from(sec[pos + 1] & 0x1F)) << 8) | u16::from(sec[pos + 2]);
        let es_len = ((usize::from(sec[pos + 3] & 0x0F)) << 8) | usize::from(sec[pos + 4]);
        let desc = &sec[pos + 5..pos + 5 + es_len];
        parsed.push((stype, pid, desc.to_vec()));
        pos += 5 + es_len;
    }
    assert_eq!(pos, end);
    assert_eq!(parsed.len(), 4);
    assert_eq!(parsed[0].0, 0x24);
    assert_eq!(parsed[0].1, 0x1011);
    assert!(parsed[0].2.windows(6).any(|w| w == [0x05, 0x04, b'H', b'E', b'V', b'C']));
    // TrueHD has ISO 639 language descriptor "eng" and no conflicting AC-3 registration tag.
    assert_eq!(parsed[1].0, 0x83);
    assert!(parsed[1].2.windows(6).any(|w| w == [0x0A, 0x04, b'e', b'n', b'g', 0x00]));
    // DTS-HD MA has DTS3 registration + "jpn" language descriptor.
    assert_eq!(parsed[2].0, 0x86);
    assert!(parsed[2].2.windows(6).any(|w| w == [0x05, 0x04, b'D', b'T', b'S', b'3']));
    assert!(parsed[2].2.windows(6).any(|w| w == [0x0A, 0x04, b'j', b'p', b'n', 0x00]));
    // PGS has "eng" language descriptor.
    assert_eq!(parsed[3].0, 0x90);
    assert!(parsed[3].2.windows(6).any(|w| w == [0x0A, 0x04, b'e', b'n', b'g', 0x00]));
}

#[test]
fn encrypted_unit_detection_and_protected_error_hint() {
    // 1. Clean 6144-byte aligned unit (32 unencrypted 192-byte packets): NOT encrypted.
    let mut clear = vec![0u8; ALIGNED_UNIT];
    for i in 0..(ALIGNED_UNIT / PACKET_192) {
        clear[i * PACKET_192 + 4] = 0x47;
    }
    assert!(!is_encrypted(&clear));

    // 2. Standard AACS encrypted aligned unit: CPI = 0b11, packet 0 has 0x47, rest ciphertext.
    let mut aacs = vec![0xABu8; ALIGNED_UNIT];
    aacs[0] = 0xC0; // CPI = 3
    aacs[4] = 0x47;
    assert!(is_encrypted(&aacs));

    // 3. CPI = 0 but bytes 16..6144 lack 0x47 sync bytes: still detected as encrypted.
    let mut broken_sync = vec![0x55u8; ALIGNED_UNIT];
    broken_sync[0] = 0x00;
    broken_sync[4] = 0x47;
    assert!(is_encrypted(&broken_sync));

    // 4. PlainClips returns Error::Protected with helpful MakeMKV + libaacs hint.
    let mut fs = MemFs::default();
    fs.insert("BDMV/STREAM/00055.m2ts", aacs.clone(), None);
    let mut plain = PlainClips::new(Box::new(fs));
    let err = match plain.open_clip("00055") {
        Ok(_) => panic!("expected Error::Protected"),
        Err(e) => e,
    };
    match err {
        Error::Protected { hint, .. } => {
            assert!(hint.contains("MakeMKV"), "hint should mention MakeMKV: {hint}");
            assert!(hint.contains("libaacs"), "hint should mention libaacs: {hint}");
        }
        other => panic!("expected Error::Protected, got {other:?}"),
    }

    // 5. copy_title also surfaces Error::Protected when a clip source yields an encrypted unit.
    let mut fs2 = MemFs::default();
    fs2.insert("BDMV/index.bdmv", build_index_bdmv(b"0200", 6, 1, 0), None);
    let video = [SynStream::video(0x1011, 0x1B, 6, 1)];
    let mpls = build_mpls(
        b"0200",
        &[SynPlayItem {
            clip_id: b"00055",
            conn: 1,
            in_time: 0,
            out_time: 45_000,
            extra_angles: &[],
            video: &video,
            audio: &[],
            pg: &[],
            sec_audio: &[],
            sec_video: &[],
            dv: &[],
        }],
        &[],
    );
    fs2.insert("BDMV/PLAYLIST/00001.mpls", mpls, None);
    let bd = scan(&mut fs2).unwrap();
    let mut raw_clips = MemClips(HashMap::from([("00055".to_owned(), aacs)]));
    let mut out = Vec::new();
    let err = bd
        .copy_title(1, &mut raw_clips, &mut out, &NullSink, &CancelToken::new())
        .unwrap_err();
    assert!(matches!(err, Error::Protected { .. }));
}

#[test]
fn copy_title_honours_cancel_token() {
    let mut fs = MemFs::default();
    fs.insert("BDMV/index.bdmv", build_index_bdmv(b"0200", 6, 1, 0), None);
    let video = [SynStream::video(0x1011, 0x1B, 6, 1)];
    let mpls = build_mpls(
        b"0200",
        &[SynPlayItem {
            clip_id: b"00001",
            conn: 1,
            in_time: 0,
            out_time: 45_000,
            extra_angles: &[],
            video: &video,
            audio: &[],
            pg: &[],
            sec_audio: &[],
            sec_video: &[],
            dv: &[],
        }],
        &[],
    );
    fs.insert("BDMV/PLAYLIST/00001.mpls", mpls, None);
    let bd = scan(&mut fs).unwrap();

    let cancel = CancelToken::new();
    cancel.cancel();
    let mut clips = MemClips(HashMap::new());
    let mut out = Vec::new();
    let err = bd
        .copy_title(1, &mut clips, &mut out, &NullSink, &cancel)
        .unwrap_err();
    assert!(matches!(err, Error::Cancelled));
}

#[test]
fn all_documented_codec_names_and_multi_packet_pmt() {
    let mut fs = MemFs::default();
    fs.insert("BDMV/index.bdmv", build_index_bdmv(b"0200", 6, 1, 0), None);
    let video = [
        SynStream::video(0x1011, 0x1B, 6, 1), // H.264
        SynStream::hevc(0x1012, 8, 1, 0, 1, false), // HEVC
        SynStream::video(0x1013, 0xEA, 6, 1), // VC-1
        SynStream::video(0x1014, 0x02, 6, 1), // MPEG-2
    ];
    let audio = [
        SynStream::audio(0x1100, 0x80, 6, 1, *b"eng"), // LPCM
        SynStream::audio(0x1101, 0x81, 6, 1, *b"eng"), // AC-3
        SynStream::audio(0x1102, 0x84, 6, 1, *b"eng"), // E-AC-3
        SynStream::audio(0x1103, 0x82, 6, 1, *b"eng"), // DTS
        SynStream::audio(0x1104, 0x85, 6, 1, *b"eng"), // DTS-HD HRA
        SynStream::audio(0x1105, 0x86, 6, 1, *b"eng"), // DTS-HD MA
        SynStream::audio(0x1106, 0x83, 6, 1, *b"eng"), // TrueHD
    ];
    // Add 16 PGS streams so the generated PMT spans multiple 188-byte TS packets.
    let pg: Vec<SynStream> = (0..16)
        .map(|i| SynStream::pgs(0x1200 + i, *b"eng"))
        .collect();

    let mpls = build_mpls(
        b"0200",
        &[SynPlayItem {
            clip_id: b"00001",
            conn: 1,
            in_time: 0,
            out_time: 45_000,
            extra_angles: &[],
            video: &video,
            audio: &audio,
            pg: &pg,
            sec_audio: &[],
            sec_video: &[],
            dv: &[],
        }],
        &[],
    );
    fs.insert("BDMV/PLAYLIST/00001.mpls", mpls, None);
    let bd = scan(&mut fs).unwrap();
    let codecs: Vec<&str> = bd.titles[0].streams.iter().map(|s| s.codec.as_str()).collect();
    assert_eq!(
        &codecs[..12],
        &[
            "H.264",
            "HEVC",
            "VC-1",
            "MPEG-2",
            "LPCM",
            "AC-3",
            "E-AC-3",
            "DTS",
            "DTS-HD HRA",
            "DTS-HD MA",
            "TrueHD",
            "PGS",
        ]
    );

    // Remux 1 packet and verify the multi-packet PMT reassembles with valid CRC-32.
    let clip = make_pes_pkt192(0x1011, 0, 0xE0, 0, None, 0x77).to_vec();
    let mut clips = MemClips(HashMap::from([("00001".to_owned(), clip)]));
    let mut out = Vec::new();
    bd.copy_title(1, &mut clips, &mut out, &NullSink, &CancelToken::new())
        .unwrap();

    let pmt_pkts: Vec<&[u8; PACKET_188]> = out
        .as_chunks::<PACKET_188>()
        .0
        .iter()
        .filter(|p| ((u16::from(p[1] & 0x1F) << 8) | u16::from(p[2])) == PMT_PID)
        .collect();
    assert!(pmt_pkts.len() >= 2, "expected multi-packet PMT for 27 streams");
    assert_eq!(pmt_pkts[0][1] & 0x40, 0x40); // PUSI on first
    assert_eq!(pmt_pkts[1][1] & 0x40, 0x00); // no PUSI on continuation
    assert_eq!(pmt_pkts[0][3] & 0x0F, 0);
    assert_eq!(pmt_pkts[1][3] & 0x0F, 1);

    let mut reassembled = Vec::new();
    reassembled.extend_from_slice(&pmt_pkts[0][5..]); // skip pointer_field
    for p in &pmt_pkts[1..] {
        reassembled.extend_from_slice(&p[4..]);
    }
    let sec_len = ((usize::from(reassembled[1] & 0x0F)) << 8) | usize::from(reassembled[2]);
    let full_sec = &reassembled[..3 + sec_len];
    assert_eq!(mpeg2_crc32(full_sec), 0);
}

#[test]
fn lba_mapping_and_libbluray_probe_are_safe() {
    let extents = [
        Extent { lba: 1000, bytes: 4096 },
        Extent { lba: 2000, bytes: 2048 },
    ];
    assert_eq!(crate::ts::byte_offset_to_lba(&extents, 0), Some(1000));
    assert_eq!(crate::ts::byte_offset_to_lba(&extents, 2048), Some(1001));
    assert_eq!(crate::ts::byte_offset_to_lba(&extents, 4096), Some(2000));

    // Must never panic whether libbluray is installed or absent.
    let _ = crate::libbluray_available();
}
