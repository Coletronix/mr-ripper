//! High-speed 192-byte BDAV -> 188-byte MPEG-2 Transport Stream remuxer.
//!
//! Plays items in playlist order, trims to `[in_time, out_time)`, rewrites PCR/OPCR/PTS/DTS with
//! 33-bit wrap-safe modular arithmetic so the clock is continuous across clip joins, writes one
//! consistent PAT/PMT with HDMV & codec registration descriptors, filters out PIDs outside the
//! playlist's stream table, and repairs continuity counters.

use crate::ClipMetadata;
use crate::crypto::{
    ALIGNED_UNIT, ClipSource, ENCRYPTED_IO_SENTINEL, PACKET_188, PACKET_192, is_encrypted,
    protected_error, read_up_to,
};
use crate::mpls::Playlist;
use mrr_core::{CancelToken, Error, Event, EventSink, Extent, Progress, Result, SECTOR};
use std::io::Write;
use std::time::{Duration, Instant};

/// 33-bit mask for MPEG-2 TS 90 kHz timestamps (PTS, DTS, PCR base).
pub const PTS_MASK: u64 = (1u64 << 33) - 1;

pub const PAT_PID: u16 = 0x0000;
pub const PMT_PID: u16 = 0x0100;
const PROGRAM_NUMBER: u16 = 0x0001;

/// Read 64 aligned units (384 KiB) per I/O call for high throughput (100+ MB/s).
const READ_BUF_BYTES: usize = 64 * ALIGNED_UNIT;
/// Flush output in 256 KiB batches to avoid small `write` syscalls.
const OUT_BUF_FLUSH: usize = 256 * 1024;
/// Re-emit PAT/PMT periodically so players and FFmpeg can probe/seek cleanly anywhere.
const PSI_INTERVAL_PACKETS: u64 = 2000;
/// Throttle `Event::Progress` to ~8 updates/sec (within the 5-10 Hz contract).
const PROGRESS_INTERVAL: Duration = Duration::from_millis(125);

/// Summary statistics returned by [`crate::BdScan::copy_title`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CopyStats {
    pub bytes_read: u64,
    pub bytes_written: u64,
    pub packets_written: u64,
    pub packets_dropped: u64,
    pub clips_copied: usize,
    pub duration: Duration,
}

/// Elementary stream descriptor entry for PMT generation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PmtStream {
    pub pid: u16,
    pub coding_type: u8,
    pub lang: [u8; 3],
}

/// Signed difference `(a - b)` in 33-bit modular 90 kHz timestamp space (`[-2^32, 2^32 - 1]`).
#[inline]
pub fn pts_diff(a: u64, b: u64) -> i64 {
    let d = a.wrapping_sub(b) & PTS_MASK;
    if d >= (1u64 << 32) {
        (d as i64) - (1i64 << 33)
    } else {
        d as i64
    }
}

/// Add a modular 33-bit offset to a 90 kHz timestamp.
#[inline]
pub fn pts_add_mod(ts: u64, offset_90k: u64) -> u64 {
    ts.wrapping_add(offset_90k) & PTS_MASK
}

/// Decode a 33-bit PTS or DTS from its 5-byte PES representation.
#[inline]
pub fn decode_pes_ts(b: &[u8]) -> u64 {
    ((u64::from(b[0]) & 0x0E) << 29)
        | (u64::from(b[1]) << 22)
        | ((u64::from(b[2]) & 0xFE) << 14)
        | (u64::from(b[3]) << 7)
        | ((u64::from(b[4]) & 0xFE) >> 1)
}

/// Encode a 33-bit PTS or DTS into its 5-byte PES representation (`prefix` is `0x20`, `0x30`, or
/// `0x10`).
#[inline]
pub fn encode_pes_ts(b: &mut [u8], prefix: u8, ts: u64) {
    b[0] = (prefix & 0xF0) | (((ts >> 29) as u8) & 0x0E) | 0x01;
    b[1] = (ts >> 22) as u8;
    b[2] = (((ts >> 14) as u8) & 0xFE) | 0x01;
    b[3] = (ts >> 7) as u8;
    b[4] = (((ts << 1) as u8) & 0xFE) | 0x01;
}

/// Decode the 33-bit 90 kHz PCR base from its 6-byte adaptation-field representation.
#[inline]
pub fn decode_pcr_base(b: &[u8]) -> u64 {
    (u64::from(b[0]) << 25)
        | (u64::from(b[1]) << 17)
        | (u64::from(b[2]) << 9)
        | (u64::from(b[3]) << 1)
        | (u64::from(b[4]) >> 7)
}

/// Rewrite the 33-bit 90 kHz PCR base while preserving the 6 reserved bits and 9-bit 27 MHz
/// extension.
#[inline]
pub fn encode_pcr_base(b: &mut [u8], base: u64) {
    b[0] = (base >> 25) as u8;
    b[1] = (base >> 17) as u8;
    b[2] = (base >> 9) as u8;
    b[3] = (base >> 1) as u8;
    b[4] = (((base & 1) as u8) << 7) | (b[4] & 0x7F);
}

/// Standard ITU-T H.222.0 / MPEG-2 PSI CRC-32 (polynomial `0x04C11DB7`, init `0xFFFFFFFF`, no
/// final XOR).
pub fn mpeg2_crc32(data: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut t = [0u32; 256];
        let mut i = 0usize;
        while i < 256 {
            let mut crc = (i as u32) << 24;
            let mut b = 0;
            while b < 8 {
                if (crc & 0x8000_0000) != 0 {
                    crc = (crc << 1) ^ 0x04C1_1DB7;
                } else {
                    crc <<= 1;
                }
                b += 1;
            }
            t[i] = crc;
            i += 1;
        }
        t
    };

    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        let idx = ((crc >> 24) as u8 ^ byte) as usize;
        crc = (crc << 8) ^ TABLE[idx];
    }
    crc
}

/// Build the raw PAT PSI section (without the leading pointer_field byte).
pub fn build_pat_section() -> Vec<u8> {
    let mut sec = vec![
        0x00, // table_id = PAT
        0xB0, // section_syntax_indicator = 1, '0', reserved '11', len hi = 0
        0x0D, // section_length = 13 (5 header + 4 entry + 4 CRC)
        0x00,
        0x01, // transport_stream_id = 1
        0xC1, // reserved '11', version = 0, current_next = 1
        0x00, // section_number = 0
        0x00, // last_section_number = 0
        (PROGRAM_NUMBER >> 8) as u8,
        (PROGRAM_NUMBER & 0xFF) as u8,
        0xE0 | ((PMT_PID >> 8) as u8 & 0x1F),
        (PMT_PID & 0xFF) as u8,
    ];
    let crc = mpeg2_crc32(&sec);
    sec.extend_from_slice(&crc.to_be_bytes());
    sec
}

/// Build the raw PMT PSI section with a program-level `HDMV` registration descriptor and
/// per-stream registration and ISO 639 language descriptors that FFmpeg recognises.
pub fn build_pmt_section(pcr_pid: u16, streams: &[PmtStream]) -> Vec<u8> {
    // Program-level HDMV registration descriptor tells FFmpeg to use Blu-ray HDMV stream types
    // (`0x80` = pcm_bluray, `0x83` = truehd, `0x90` = hdmv_pgs_subtitle, etc.).
    let prog_info: &[u8] = &[0x05, 0x04, b'H', b'D', b'M', b'V'];

    let mut sec = Vec::with_capacity(64 + streams.len() * 16);
    sec.push(0x02); // table_id = PMT
    sec.push(0xB0); // placeholder for section_length hi
    sec.push(0x00); // placeholder for section_length lo
    sec.push((PROGRAM_NUMBER >> 8) as u8);
    sec.push((PROGRAM_NUMBER & 0xFF) as u8);
    sec.push(0xC1); // version 0, current_next = 1
    sec.push(0x00); // section_number
    sec.push(0x00); // last_section_number
    sec.push(0xE0 | ((pcr_pid >> 8) as u8 & 0x1F));
    sec.push((pcr_pid & 0xFF) as u8);
    sec.push(0xF0 | (((prog_info.len() >> 8) as u8) & 0x0F));
    sec.push((prog_info.len() & 0xFF) as u8);
    sec.extend_from_slice(prog_info);

    let mut es_desc = Vec::with_capacity(16);
    for s in streams {
        es_desc.clear();
        if let Some(reg_id) = es_registration_tag(s.coding_type) {
            es_desc.push(0x05); // registration_descriptor
            es_desc.push(0x04);
            es_desc.extend_from_slice(reg_id);
        }
        if s.lang.iter().all(|b| b.is_ascii_alphabetic()) {
            es_desc.push(0x0A); // ISO_639_language_descriptor
            es_desc.push(0x04);
            es_desc.extend_from_slice(&s.lang);
            es_desc.push(0x00); // audio_type = undefined
        }

        // MPEG-2 PSI sections are capped at 1024 bytes total (including 4-byte CRC).
        let entry_len = 5 + es_desc.len();
        if sec.len() + entry_len + 4 > 1024 {
            break;
        }
        sec.push(s.coding_type);
        sec.push(0xE0 | ((s.pid >> 8) as u8 & 0x1F));
        sec.push((s.pid & 0xFF) as u8);
        sec.push(0xF0 | (((es_desc.len() >> 8) as u8) & 0x0F));
        sec.push((es_desc.len() & 0xFF) as u8);
        sec.extend_from_slice(&es_desc);
    }

    let section_length = (sec.len() - 3) + 4;
    sec[1] = 0xB0 | (((section_length >> 8) as u8) & 0x0F);
    sec[2] = (section_length & 0xFF) as u8;

    let crc = mpeg2_crc32(&sec);
    sec.extend_from_slice(&crc.to_be_bytes());
    sec
}

/// Elementary-stream registration fourcc for codecs where FFmpeg/players expect one.
/// TrueHD (`0x83`), PGS (`0x90`), and TextST (`0x92`) rely on the program-level `HDMV` descriptor.
fn es_registration_tag(coding_type: u8) -> Option<&'static [u8; 4]> {
    match coding_type {
        0xEA => Some(b"VC-1"),
        0x24 => Some(b"HEVC"),
        0x80 => Some(b"HDMV"),
        0x81 => Some(b"AC-3"),
        0x82 => Some(b"DTS1"),
        0x84 | 0xA1 => Some(b"EAC3"),
        0x85 | 0xA2 => Some(b"DTS2"),
        0x86 => Some(b"DTS3"),
        _ => None,
    }
}

/// Packetize a PSI section (PAT or PMT) into one or more 188-byte TS packets, advancing the
/// continuity counter for `pid`.
fn emit_psi_section(
    pid: u16,
    section: &[u8],
    cc: &mut [u8; 8192],
    seen: &mut [bool; 8192],
    out: &mut Vec<u8>,
) -> u64 {
    let mut offset = 0usize;
    let mut packets = 0u64;
    while offset < section.len() {
        let first = offset == 0;
        let idx = pid as usize;
        let counter = if seen[idx] {
            cc[idx] = (cc[idx] + 1) & 0x0F;
            cc[idx]
        } else {
            seen[idx] = true;
            cc[idx] = 0;
            0
        };

        let mut pkt = [0xFFu8; PACKET_188];
        pkt[0] = 0x47;
        pkt[1] = (if first { 0x40 } else { 0x00 }) | ((pid >> 8) as u8 & 0x1F);
        pkt[2] = (pid & 0xFF) as u8;
        pkt[3] = 0x10 | counter; // payload only

        let payload_start = if first {
            pkt[4] = 0x00; // pointer_field
            5
        } else {
            4
        };
        let cap = PACKET_188 - payload_start;
        let take = (section.len() - offset).min(cap);
        pkt[payload_start..payload_start + take].copy_from_slice(&section[offset..offset + take]);
        offset += take;

        out.extend_from_slice(&pkt);
        packets += 1;
    }
    packets
}

/// Remux a playlist's clips into a single continuous 188-byte MPEG-2 TS stream.
#[allow(clippy::too_many_arguments)]
pub(crate) fn remux_playlist(
    playlist: &Playlist,
    pmt_streams: &[PmtStream],
    pcr_pid: u16,
    primary_video_pid: Option<u16>,
    total_bytes_estimate: u64,
    clip_meta: &std::collections::HashMap<String, ClipMetadata>,
    clips: &mut dyn ClipSource,
    out: &mut dyn Write,
    sink: &dyn EventSink,
    cancel: &CancelToken,
) -> Result<CopyStats> {
    let started = Instant::now();
    let mut last_progress = started;

    let pat_section = build_pat_section();
    let pmt_section = build_pmt_section(pcr_pid, pmt_streams);

    // Direct O(1) lookup tables indexed by 13-bit PID.
    let mut allowed = vec![false; 8192];
    for s in pmt_streams {
        if (s.pid as usize) < 8192 {
            allowed[s.pid as usize] = true;
        }
    }
    if (pcr_pid as usize) < 8192 {
        allowed[pcr_pid as usize] = true;
    }
    // Always strip original PAT/PMT/null packets; we emit our own consistent PAT/PMT.
    allowed[PAT_PID as usize] = false;
    allowed[PMT_PID as usize] = false;
    allowed[0x1FFF] = false;

    let mut cc = [0u8; 8192];
    let mut seen_cc = [false; 8192];
    let mut read_buf = vec![0u8; READ_BUF_BYTES];
    let mut out_buf = Vec::with_capacity(OUT_BUF_FLUSH + PACKET_188 * 16);

    let mut stats = CopyStats::default();
    let mut smoothed_bps = 0.0f64;
    let mut last_bytes_read = 0u64;

    let first_in_90k = playlist
        .play_items
        .first()
        .map_or(0, |item| (u64::from(item.in_time) << 1) & PTS_MASK);
    let mut timeline_90k = first_in_90k;

    for item in &playlist.play_items {
        cancel.check()?;
        let dur_45k = item.duration_45k();
        if dur_45k == 0 {
            continue;
        }
        let in_90k = (u64::from(item.in_time) << 1) & PTS_MASK;
        let out_90k = (u64::from(item.out_time) << 1) & PTS_MASK;
        let dur_90k = (u64::from(dur_45k) << 1) & PTS_MASK;
        let offset_90k = timeline_90k.wrapping_sub(in_90k) & PTS_MASK;

        let meta = clip_meta.get(&item.clip_id);
        let seek_bytes = compute_seek_bytes(meta, primary_video_pid, item.in_time, item.stc_id);

        let mut reader = clips.open_clip_at(&item.clip_id, seek_bytes)?;
        stats.clips_copied += 1;

        // Emit PAT/PMT at the start of the stream and at every clip join.
        let psi_pkts = emit_psi_section(PAT_PID, &pat_section, &mut cc, &mut seen_cc, &mut out_buf)
            + emit_psi_section(PMT_PID, &pmt_section, &mut cc, &mut seen_cc, &mut out_buf);
        stats.packets_written += psi_pkts;
        let mut packets_since_psi = 0u64;

        let mut pid_active = [false; 8192];
        let mut item_started = false;
        let mut clip_byte_pos = seek_bytes;
        let mut carry_len = 0usize;
        let mut carry = [0u8; PACKET_192];
        let mut item_done = false;

        while !item_done {
            cancel.check()?;
            let n = read_up_to(&mut reader, &mut read_buf).map_err(|e| {
                if e.to_string().contains(ENCRYPTED_IO_SENTINEL) {
                    protected_error(
                        format!("Blu-ray clip {}", item.clip_id),
                        Some("Stream remained encrypted during playback"),
                    )
                } else {
                    Error::Io(e)
                }
            })?;
            if n == 0 {
                break;
            }
            stats.bytes_read += n as u64;

            // Check aligned units when starting on an aligned boundary (6144 bytes).
            if carry_len == 0 && clip_byte_pos.is_multiple_of(ALIGNED_UNIT as u64) {
                let mut u = 0;
                while u < n {
                    let end = (u + ALIGNED_UNIT).min(n);
                    if is_encrypted(&read_buf[u..end]) {
                        return Err(protected_error(
                            format!("Blu-ray clip {}", item.clip_id),
                            Some("Encrypted unit encountered while copying"),
                        ));
                    }
                    u = end;
                }
            }

            // Stitch any carry-over partial 192-byte packet from the previous read.
            let mut pos = 0usize;
            if carry_len > 0 {
                let need = PACKET_192 - carry_len;
                if n < need {
                    carry[carry_len..carry_len + n].copy_from_slice(&read_buf[..n]);
                    carry_len += n;
                    clip_byte_pos += n as u64;
                    continue;
                }
                carry[carry_len..PACKET_192].copy_from_slice(&read_buf[..need]);
                carry_len = 0;
                pos = need;
                let mut pkt = [0u8; PACKET_188];
                pkt.copy_from_slice(&carry[4..PACKET_192]);
                match process_packet(
                    &mut pkt,
                    &allowed,
                    &mut pid_active,
                    &mut item_started,
                    in_90k,
                    out_90k,
                    offset_90k,
                    primary_video_pid,
                    &item.clip_id,
                    &mut cc,
                    &mut seen_cc,
                )? {
                    PacketAction::Emit => {
                        if packets_since_psi >= PSI_INTERVAL_PACKETS {
                            let p = emit_psi_section(
                                PAT_PID,
                                &pat_section,
                                &mut cc,
                                &mut seen_cc,
                                &mut out_buf,
                            ) + emit_psi_section(
                                PMT_PID,
                                &pmt_section,
                                &mut cc,
                                &mut seen_cc,
                                &mut out_buf,
                            );
                            stats.packets_written += p;
                            packets_since_psi = 0;
                        }
                        out_buf.extend_from_slice(&pkt);
                        stats.packets_written += 1;
                        packets_since_psi += 1;
                    }
                    PacketAction::Drop => stats.packets_dropped += 1,
                    PacketAction::EndOfItem => {
                        stats.packets_dropped += 1;
                        item_done = true;
                    }
                }
            }

            // Fast path: process complete 192-byte packets directly in-place.
            while !item_done && pos + PACKET_192 <= n {
                let pkt: &mut [u8; PACKET_188] = (&mut read_buf[pos + 4..pos + PACKET_192])
                    .try_into()
                    .expect("188-byte slice");
                pos += PACKET_192;

                match process_packet(
                    pkt,
                    &allowed,
                    &mut pid_active,
                    &mut item_started,
                    in_90k,
                    out_90k,
                    offset_90k,
                    primary_video_pid,
                    &item.clip_id,
                    &mut cc,
                    &mut seen_cc,
                )? {
                    PacketAction::Emit => {
                        if packets_since_psi >= PSI_INTERVAL_PACKETS {
                            let p = emit_psi_section(
                                PAT_PID,
                                &pat_section,
                                &mut cc,
                                &mut seen_cc,
                                &mut out_buf,
                            ) + emit_psi_section(
                                PMT_PID,
                                &pmt_section,
                                &mut cc,
                                &mut seen_cc,
                                &mut out_buf,
                            );
                            stats.packets_written += p;
                            packets_since_psi = 0;
                        }
                        out_buf.extend_from_slice(pkt);
                        stats.packets_written += 1;
                        packets_since_psi += 1;
                    }
                    PacketAction::Drop => stats.packets_dropped += 1,
                    PacketAction::EndOfItem => {
                        stats.packets_dropped += 1;
                        item_done = true;
                    }
                }

                if out_buf.len() >= OUT_BUF_FLUSH {
                    out.write_all(&out_buf)?;
                    stats.bytes_written += out_buf.len() as u64;
                    out_buf.clear();
                }
            }

            if !item_done && pos < n {
                carry_len = n - pos;
                carry[..carry_len].copy_from_slice(&read_buf[pos..n]);
            }
            clip_byte_pos += n as u64;

            // Throttled progress reporting (~8 Hz) with LBA when extents are known.
            let now = Instant::now();
            let elapsed = now.saturating_duration_since(last_progress);
            if elapsed >= PROGRESS_INTERVAL {
                let delta_bytes = stats.bytes_read.saturating_sub(last_bytes_read);
                let inst_bps = delta_bytes as f64 / elapsed.as_secs_f64();
                smoothed_bps = if smoothed_bps == 0.0 {
                    inst_bps
                } else {
                    0.7 * smoothed_bps + 0.3 * inst_bps
                };
                last_bytes_read = stats.bytes_read;
                last_progress = now;

                let lba = meta
                    .and_then(|m| m.extents.as_deref())
                    .and_then(|ext| byte_offset_to_lba(ext, clip_byte_pos));
                sink.send(Event::Progress(Progress {
                    done: stats.bytes_read,
                    total: total_bytes_estimate.max(stats.bytes_read),
                    bytes_per_second: smoothed_bps,
                    lba,
                }));
            }
        }

        timeline_90k = pts_add_mod(timeline_90k, dur_90k);
    }

    if !out_buf.is_empty() {
        out.write_all(&out_buf)?;
        stats.bytes_written += out_buf.len() as u64;
        out_buf.clear();
    }
    out.flush()?;

    stats.duration = started.elapsed();
    let final_bps = if stats.duration.as_secs_f64() > 0.0 {
        stats.bytes_read as f64 / stats.duration.as_secs_f64()
    } else {
        0.0
    };
    sink.send(Event::Progress(Progress {
        done: stats.bytes_read,
        total: total_bytes_estimate.max(stats.bytes_read),
        bytes_per_second: final_bps,
        lba: None,
    }));

    Ok(stats)
}

enum PacketAction {
    Emit,
    Drop,
    EndOfItem,
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn process_packet(
    pkt: &mut [u8; PACKET_188],
    allowed: &[bool],
    pid_active: &mut [bool; 8192],
    item_started: &mut bool,
    in_90k: u64,
    out_90k: u64,
    offset_90k: u64,
    primary_video_pid: Option<u16>,
    clip_id: &str,
    cc: &mut [u8; 8192],
    seen_cc: &mut [bool; 8192],
) -> Result<PacketAction> {
    if pkt[0] != 0x47 {
        return Ok(PacketAction::Drop);
    }
    // Drop packets flagged with transport_error_indicator.
    if (pkt[1] & 0x80) != 0 {
        return Ok(PacketAction::Drop);
    }

    let pid = (u16::from(pkt[1] & 0x1F) << 8) | u16::from(pkt[2]);
    let pid_idx = pid as usize;
    if !allowed[pid_idx] {
        return Ok(PacketAction::Drop);
    }

    // TS-level scrambling bits must be zero in decrypted streams.
    if (pkt[3] >> 6) != 0 {
        return Err(protected_error(
            format!("Blu-ray clip {clip_id}"),
            Some("Transport stream packets are scrambled"),
        ));
    }

    let pusi = (pkt[1] & 0x40) != 0;
    let afc = (pkt[3] >> 4) & 0x03;
    if afc == 0 {
        return Ok(PacketAction::Drop);
    }
    let has_af = afc == 2 || afc == 3;
    let has_payload = afc == 1 || afc == 3;

    let mut af_len = 0usize;
    let mut pcr_base: Option<u64> = None;
    let mut has_opcr = false;

    if has_af {
        af_len = pkt[4] as usize;
        if 5 + af_len > PACKET_188 {
            return Ok(PacketAction::Drop);
        }
        if af_len >= 1 {
            let flags = pkt[5];
            if (flags & 0x10) != 0 && af_len >= 7 {
                pcr_base = Some(decode_pcr_base(&pkt[6..12]));
            }
            if (flags & 0x08) != 0 && af_len >= 13 {
                has_opcr = true;
            }
        }
    }

    let payload_offset = if has_af { 5 + af_len } else { 4 };
    let mut pes_pts_offset: Option<usize> = None;
    let mut pes_pts_prefix: u8 = 0;
    let mut pes_pts: Option<u64> = None;
    let mut pes_dts_offset: Option<usize> = None;
    let mut pes_dts: Option<u64> = None;

    if pusi && has_payload && payload_offset + 9 <= PACKET_188 {
        let pes = &pkt[payload_offset..];
        if pes[0] == 0x00 && pes[1] == 0x00 && pes[2] == 0x01 && pes_has_optional_header(pes[3])
            && (pes[6] & 0xC0) == 0x80
        {
            let pts_dts_flags = (pes[7] >> 6) & 0x03;
            let hdr_len = pes[8] as usize;
            if (pts_dts_flags == 0b10 || pts_dts_flags == 0b11)
                && hdr_len >= 5
                && payload_offset + 9 + 5 <= PACKET_188
            {
                let off = payload_offset + 9;
                pes_pts = Some(decode_pes_ts(&pkt[off..off + 5]));
                pes_pts_offset = Some(off);
                pes_pts_prefix = if pts_dts_flags == 0b11 { 0x30 } else { 0x20 };

                if pts_dts_flags == 0b11 && hdr_len >= 10 && payload_offset + 9 + 10 <= PACKET_188 {
                    let dts_off = payload_offset + 14;
                    pes_dts = Some(decode_pes_ts(&pkt[dts_off..dts_off + 5]));
                    pes_dts_offset = Some(dts_off);
                }
            }
        }
    }

    // In/out trimming on `[in_90k, out_90k)`.
    if let Some(pts) = pes_pts {
        let in_d = pts_diff(pts, in_90k);
        let out_d = pts_diff(pts, out_90k);
        if in_d >= 0 && out_d < 0 {
            pid_active[pid_idx] = true;
            *item_started = true;
        } else {
            pid_active[pid_idx] = false;
            // Once primary video is more than 1s past `out_90k`, interleaved audio/subtitles
            // inside `[in_90k, out_90k)` have flushed and we can stop reading the rest of the clip.
            if out_d >= 90_000 && primary_video_pid == Some(pid) {
                return Ok(PacketAction::EndOfItem);
            }
            return Ok(PacketAction::Drop);
        }
    } else if has_payload {
        if pusi {
            if !*item_started {
                return Ok(PacketAction::Drop);
            }
            pid_active[pid_idx] = true;
        } else if !pid_active[pid_idx] {
            return Ok(PacketAction::Drop);
        }
    } else if let Some(pcr) = pcr_base {
        let in_d = pts_diff(pcr, in_90k);
        let out_d = pts_diff(pcr, out_90k);
        let within_start = in_d >= 0 || (*item_started && in_d >= -45_000);
        if !within_start || out_d >= 0 {
            if out_d >= 90_000 && primary_video_pid.is_none() {
                return Ok(PacketAction::EndOfItem);
            }
            return Ok(PacketAction::Drop);
        }
    } else {
        // Adaptation-field-only packet without PCR (stuffing).
        return Ok(PacketAction::Drop);
    }

    // Rewrite PCR/OPCR and clear discontinuity_indicator since our output clock is continuous.
    if has_af && af_len >= 1 {
        pkt[5] &= !0x80;
        if let Some(base) = pcr_base {
            encode_pcr_base(&mut pkt[6..12], pts_add_mod(base, offset_90k));
        }
        if has_opcr {
            let opcr_base = decode_pcr_base(&pkt[12..18]);
            encode_pcr_base(&mut pkt[12..18], pts_add_mod(opcr_base, offset_90k));
        }
    }

    // Rewrite PTS and DTS in-place.
    if let (Some(off), Some(pts)) = (pes_pts_offset, pes_pts) {
        encode_pes_ts(&mut pkt[off..off + 5], pes_pts_prefix, pts_add_mod(pts, offset_90k));
    }
    if let (Some(off), Some(dts)) = (pes_dts_offset, pes_dts) {
        encode_pes_ts(&mut pkt[off..off + 5], 0x10, pts_add_mod(dts, offset_90k));
    }

    // Repair continuity counter: increment only for packets carrying payload.
    let counter = if has_payload {
        if seen_cc[pid_idx] {
            cc[pid_idx] = (cc[pid_idx] + 1) & 0x0F;
            cc[pid_idx]
        } else {
            seen_cc[pid_idx] = true;
            cc[pid_idx] = 0;
            0
        }
    } else {
        cc[pid_idx]
    };
    pkt[3] = (pkt[3] & 0xF0) | counter;

    Ok(PacketAction::Emit)
}

#[inline]
fn pes_has_optional_header(stream_id: u8) -> bool {
    !matches!(
        stream_id,
        0xBC | 0xBE | 0xBF | 0xF0 | 0xF1 | 0xF2 | 0xF8 | 0xFF
    )
}

/// Compute a 6144-byte-aligned starting byte offset into a clip from its CLPI EP map.
fn compute_seek_bytes(
    meta: Option<&ClipMetadata>,
    primary_video_pid: Option<u16>,
    in_time_45k: u32,
    stc_id: u8,
) -> u64 {
    let Some(clpi) = meta.and_then(|m| m.clpi.as_ref()) else {
        return 0;
    };
    // If `in_time` is at or before the STC start, start from byte 0.
    if let Some(stc) = clpi.stc(stc_id)
        && in_time_45k <= stc.presentation_start_time
    {
        return 0;
    }
    let Some(spn) = clpi.ep_map.lookup_spn(primary_video_pid, in_time_45k) else {
        return 0;
    };
    let raw = u64::from(spn) * PACKET_192 as u64;
    (raw / ALIGNED_UNIT as u64) * ALIGNED_UNIT as u64
}

/// Map a byte offset inside a clip file to an absolute disc LBA using its UDF extents.
pub(crate) fn byte_offset_to_lba(extents: &[Extent], mut byte_offset: u64) -> Option<u64> {
    for ext in extents {
        if byte_offset < ext.bytes {
            return Some(ext.lba + byte_offset / SECTOR as u64);
        }
        byte_offset -= ext.bytes;
    }
    extents
        .last()
        .map(|ext| ext.lba + ext.bytes / SECTOR as u64)
}

/// Convert a byte range `[start, end)` within a file's extents to `(first, one past the last)`
/// regions for `Title::regions`.
pub(crate) fn byte_range_to_regions(
    extents: &[Extent],
    start: u64,
    end: u64,
    out: &mut Vec<(u64, u64)>,
) {
    if end <= start {
        return;
    }
    let sector = SECTOR as u64;
    let mut file_pos = 0u64;
    for ext in extents {
        let ext_end = file_pos.saturating_add(ext.bytes);
        let ov_start = start.max(file_pos);
        let ov_end = end.min(ext_end);
        if ov_end > ov_start {
            let rel_start = ov_start - file_pos;
            let rel_end = ov_end - file_pos;
            let first_lba = ext.lba + rel_start / sector;
            let last_lba_excl = ext.lba + rel_end.div_ceil(sector);
            if last_lba_excl > first_lba {
                if let Some(prev) = out.last_mut()
                    && prev.1 == first_lba
                {
                    prev.1 = last_lba_excl;
                } else {
                    out.push((first_lba, last_lba_excl));
                }
            }
        }
        file_pos = ext_end;
        if file_pos >= end {
            break;
        }
    }
}
