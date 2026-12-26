//! Parser for `BDMV/CLIPINF/*.clpi` Clip Information files: ClipInfo, SequenceInfo (STC),
//! ProgramInfo, and CPI EP map (time-to-packet lookup).

use crate::parse::{Reader, duration_45k, normalize_lang};
use mrr_core::{Error, Result};

/// Parsed `.clpi` clip information file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipInfoFile {
    pub version: String,
    pub clip: ClipInfo,
    pub sequence: SequenceInfo,
    pub program: ProgramInfo,
    pub ep_map: EpMap,
}

impl ClipInfoFile {
    /// Look up the `pcr_pid` for a given STC sequence id, falling back to the first STC's PCR PID.
    pub fn pcr_pid(&self, stc_id: u8) -> Option<u16> {
        for atc in &self.sequence.atc_sequences {
            if let Some(stc) = atc.stc_sequences.get(stc_id as usize) {
                return Some(stc.pcr_pid);
            }
        }
        self.sequence
            .atc_sequences
            .first()
            .and_then(|atc| atc.stc_sequences.first())
            .map(|stc| stc.pcr_pid)
    }

    /// Look up the STC sequence matching `stc_id`.
    pub fn stc(&self, stc_id: u8) -> Option<&StcSequence> {
        for atc in &self.sequence.atc_sequences {
            if let Some(stc) = atc.stc_sequences.get(stc_id as usize) {
                return Some(stc);
            }
        }
        self.sequence
            .atc_sequences
            .first()
            .and_then(|atc| atc.stc_sequences.first())
    }

    /// Find program stream metadata for `pid`.
    pub fn program_stream(&self, pid: u16) -> Option<&ProgramStream> {
        self.program
            .sequences
            .iter()
            .flat_map(|seq| seq.streams.iter())
            .find(|s| s.pid == pid)
    }

    /// Total presentation duration across the clip's STC sequence (45 kHz ticks), if known.
    pub fn stc_duration_45k(&self, stc_id: u8) -> Option<u32> {
        let stc = self.stc(stc_id)?;
        let d = duration_45k(stc.presentation_start_time, stc.presentation_end_time);
        (d > 0).then_some(d)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClipInfo {
    pub clip_stream_type: u8,
    pub application_type: u8,
    pub is_atc_delta: bool,
    pub ts_recording_rate: u32,
    /// Total 192-byte source packets in the corresponding `.m2ts` file.
    pub num_source_packets: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SequenceInfo {
    pub atc_sequences: Vec<AtcSequence>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AtcSequence {
    pub spn_atc_start: u32,
    pub offset_stc_id: u8,
    pub stc_sequences: Vec<StcSequence>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StcSequence {
    pub pcr_pid: u16,
    pub spn_stc_start: u32,
    pub presentation_start_time: u32,
    pub presentation_end_time: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProgramInfo {
    pub sequences: Vec<ProgramSequence>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgramSequence {
    pub spn_start: u32,
    pub program_map_pid: u16,
    pub streams: Vec<ProgramStream>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgramStream {
    pub pid: u16,
    pub coding_type: u8,
    pub format: u8,
    pub rate: u8,
    pub aspect: u8,
    pub oc_flag: bool,
    pub char_code: u8,
    pub lang: String,
    pub raw_lang: [u8; 3],
    pub cr_flag: bool,
    pub dynamic_range_type: u8,
    pub color_space: u8,
    pub hdr_plus_flag: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EpMap {
    pub entries: Vec<EpMapEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EpMapEntry {
    pub pid: u16,
    pub ep_stream_type: u8,
    pub coarse: Vec<EpCoarse>,
    pub fine: Vec<EpFine>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EpCoarse {
    pub ref_ep_fine_id: u32,
    /// Bits 31..18 of the 45 kHz PTS (bits 32..19 of 90 kHz PTS).
    pub pts_ep: u16,
    /// Full 32-bit SPN of `ref_ep_fine_id` (upper 15 bits shared with owned fine entries).
    pub spn_ep: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EpFine {
    pub is_angle_change_point: bool,
    pub i_end_position_offset: u8,
    /// Bits 17..7 of the 45 kHz PTS (bits 18..8 of 90 kHz PTS).
    pub pts_ep: u16,
    /// Lower 17 bits of the source packet number.
    pub spn_ep: u32,
}

impl EpMapEntry {
    /// Iterator of resolved `(pts_45k, spn)` entry points in ascending order.
    pub fn points(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        self.coarse.iter().enumerate().flat_map(|(i, c)| {
            let start = c.ref_ep_fine_id as usize;
            let end = self
                .coarse
                .get(i + 1)
                .map_or(self.fine.len(), |next| next.ref_ep_fine_id as usize)
                .min(self.fine.len());
            let start = start.min(end);
            let pts_hi = u32::from(c.pts_ep) << 18;
            let spn_hi = c.spn_ep & !0x0001_FFFF;
            self.fine[start..end].iter().map(move |f| {
                let pts_45k = pts_hi | (u32::from(f.pts_ep) << 7);
                let spn = spn_hi | (f.spn_ep & 0x0001_FFFF);
                (pts_45k, spn)
            })
        })
    }

    /// Find the last entry-point SPN at or before `timestamp_45k`.
    pub fn lookup_spn(&self, timestamp_45k: u32) -> Option<u32> {
        let mut best: Option<u32> = None;
        for (pts, spn) in self.points() {
            if pts <= timestamp_45k {
                best = Some(spn);
            } else {
                break;
            }
        }
        best
    }

    /// Find the first entry-point SPN at or after `timestamp_45k`.
    pub fn lookup_spn_ceil(&self, timestamp_45k: u32) -> Option<u32> {
        for (pts, spn) in self.points() {
            if pts >= timestamp_45k {
                return Some(spn);
            }
        }
        None
    }
}

impl EpMap {
    /// Primary video (first) EP map entry, if present.
    pub fn primary(&self) -> Option<&EpMapEntry> {
        self.entries.first()
    }

    /// Look up the source packet number for a 45 kHz timestamp (using `pid` if matched, else primary).
    pub fn lookup_spn(&self, pid: Option<u16>, timestamp_45k: u32) -> Option<u32> {
        let entry = pid
            .and_then(|p| self.entries.iter().find(|e| e.pid == p))
            .or_else(|| self.primary())?;
        entry.lookup_spn(timestamp_45k)
    }

    /// Estimate the `[start_spn, end_spn)` packet range for `[in_45k, out_45k]` within a clip of
    /// `total_packets` packets.
    pub fn lookup_spn_range(
        &self,
        pid: Option<u16>,
        in_45k: u32,
        out_45k: u32,
        total_packets: u32,
    ) -> Option<(u32, u32)> {
        let entry = pid
            .and_then(|p| self.entries.iter().find(|e| e.pid == p))
            .or_else(|| self.primary())?;
        if entry.coarse.is_empty() || entry.fine.is_empty() {
            return None;
        }
        let start = entry.lookup_spn(in_45k).unwrap_or(0);
        let end = entry.lookup_spn_ceil(out_45k).unwrap_or(total_packets);
        let end = end.max(start).min(total_packets);
        Some((start.min(end), end))
    }
}

/// Parse a Blu-ray `.clpi` clip information file.
pub fn parse_clpi(data: &[u8]) -> Result<ClipInfoFile> {
    let mut r = Reader::new(data);
    let magic = r.read_bytes(4)?;
    if magic != b"HDMV" {
        return Err(Error::malformed("clpi: missing HDMV header"));
    }
    let version = r.read_ascii(4)?;
    if !matches!(version.as_str(), "0100" | "0200" | "0300") {
        return Err(Error::malformed(format!(
            "clpi: unsupported version {version:?}"
        )));
    }

    let seq_addr = r.read_u32()? as usize;
    let prog_addr = r.read_u32()? as usize;
    let cpi_addr = r.read_u32()? as usize;
    let _clip_mark_addr = r.read_u32()?;
    let _ext_addr = r.read_u32()?;
    // Reserved 12 bytes complete the 40-byte header.
    r.skip(12)?;

    let clip = if r.remaining() >= 4 {
        parse_clip_info(&mut r)?
    } else {
        ClipInfo::default()
    };

    let sequence = if seq_addr != 0 {
        parse_sequence_info(data, seq_addr)?
    } else {
        SequenceInfo::default()
    };

    let program = if prog_addr != 0 {
        parse_program_info(data, prog_addr)?
    } else {
        ProgramInfo::default()
    };

    let ep_map = if cpi_addr != 0 {
        parse_cpi(data, cpi_addr)?
    } else {
        EpMap::default()
    };

    Ok(ClipInfoFile {
        version,
        clip,
        sequence,
        program,
        ep_map,
    })
}

fn parse_clip_info(r: &mut Reader<'_>) -> Result<ClipInfo> {
    let len = r.read_u32()? as usize;
    if len == 0 {
        return Ok(ClipInfo::default());
    }
    let mut sub = r.subslice(r.pos(), len)?;
    r.skip(len)?;

    let _reserved = sub.read_u16()?;
    let clip_stream_type = sub.read_u8()?;
    let application_type = sub.read_u8()?;
    let flags = sub.read_u32()?;
    let is_atc_delta = (flags & 1) != 0;
    let ts_recording_rate = sub.read_u32()?;
    let num_source_packets = sub.read_u32()?;

    Ok(ClipInfo {
        clip_stream_type,
        application_type,
        is_atc_delta,
        ts_recording_rate,
        num_source_packets,
    })
}

fn parse_sequence_info(data: &[u8], offset: usize) -> Result<SequenceInfo> {
    let mut r = Reader::new(data);
    r.seek(offset)?;
    let len = r.read_u32()? as usize;
    if len == 0 {
        return Ok(SequenceInfo::default());
    }
    let mut sub = r.subslice(r.pos(), len)?;

    let _reserved = sub.read_u8()?;
    let num_atc = sub.read_u8()? as usize;
    let mut atc_sequences = Vec::with_capacity(num_atc);
    for _ in 0..num_atc {
        let spn_atc_start = sub.read_u32()?;
        let num_stc = sub.read_u8()? as usize;
        let offset_stc_id = sub.read_u8()?;
        let mut stc_sequences = Vec::with_capacity(num_stc);
        for _ in 0..num_stc {
            let pcr_pid = sub.read_u16()?;
            let spn_stc_start = sub.read_u32()?;
            let presentation_start_time = sub.read_u32()?;
            let presentation_end_time = sub.read_u32()?;
            stc_sequences.push(StcSequence {
                pcr_pid,
                spn_stc_start,
                presentation_start_time,
                presentation_end_time,
            });
        }
        atc_sequences.push(AtcSequence {
            spn_atc_start,
            offset_stc_id,
            stc_sequences,
        });
    }
    Ok(SequenceInfo { atc_sequences })
}

fn parse_program_info(data: &[u8], offset: usize) -> Result<ProgramInfo> {
    let mut r = Reader::new(data);
    r.seek(offset)?;
    let len = r.read_u32()? as usize;
    if len == 0 {
        return Ok(ProgramInfo::default());
    }
    let mut sub = r.subslice(r.pos(), len)?;

    let _reserved = sub.read_u8()?;
    let num_prog = sub.read_u8()? as usize;
    let mut sequences = Vec::with_capacity(num_prog);
    for _ in 0..num_prog {
        let spn_start = sub.read_u32()?;
        let program_map_pid = sub.read_u16()?;
        let num_streams = sub.read_u8()? as usize;
        let _num_groups = sub.read_u8()?;
        let mut streams = Vec::with_capacity(num_streams);
        for _ in 0..num_streams {
            streams.push(parse_program_stream(&mut sub)?);
        }
        sequences.push(ProgramSequence {
            spn_start,
            program_map_pid,
            streams,
        });
    }
    Ok(ProgramInfo { sequences })
}

fn parse_program_stream(r: &mut Reader<'_>) -> Result<ProgramStream> {
    let pid = r.read_u16()?;
    let info_len = r.read_u8()? as usize;
    let mut info = r.subslice(r.pos(), info_len)?;
    r.skip(info_len)?;

    let coding_type = info.read_u8()?;
    let mut format = 0u8;
    let mut rate = 0u8;
    let mut aspect = 0u8;
    let mut oc_flag = false;
    let mut char_code = 0u8;
    let mut raw_lang = [0u8; 3];
    let mut cr_flag = false;
    let mut dynamic_range_type = 0u8;
    let mut color_space = 0u8;
    let mut hdr_plus_flag = false;

    match coding_type {
        0x01 | 0x02 | 0x1B | 0x20 | 0xEA => {
            if info.remaining() >= 2 {
                let b1 = info.read_u8()?;
                let b2 = info.read_u8()?;
                format = b1 >> 4;
                rate = b1 & 0x0F;
                aspect = b2 >> 4;
                oc_flag = (b2 & 0x02) != 0;
            }
        }
        0x24 => {
            if info.remaining() >= 2 {
                let b1 = info.read_u8()?;
                let b2 = info.read_u8()?;
                format = b1 >> 4;
                rate = b1 & 0x0F;
                aspect = b2 >> 4;
                oc_flag = (b2 & 0x02) != 0;
                cr_flag = (b2 & 0x01) != 0;
            }
            if info.remaining() >= 2 {
                let b3 = info.read_u8()?;
                let b4 = info.read_u8()?;
                dynamic_range_type = b3 >> 4;
                color_space = b3 & 0x0F;
                hdr_plus_flag = (b4 & 0x80) != 0;
            }
        }
        0x03 | 0x04 | 0x80..=0x86 | 0xA1 | 0xA2 => {
            if info.remaining() >= 4 {
                let b1 = info.read_u8()?;
                format = b1 >> 4;
                rate = b1 & 0x0F;
                raw_lang.copy_from_slice(info.read_bytes(3)?);
            }
        }
        0x90 | 0x91 => {
            if info.remaining() >= 3 {
                raw_lang.copy_from_slice(info.read_bytes(3)?);
            }
        }
        0x92 if info.remaining() >= 4 => {
            char_code = info.read_u8()?;
            raw_lang.copy_from_slice(info.read_bytes(3)?);
        }
        _ => {}
    }

    Ok(ProgramStream {
        pid,
        coding_type,
        format,
        rate,
        aspect,
        oc_flag,
        char_code,
        lang: normalize_lang(&raw_lang),
        raw_lang,
        cr_flag,
        dynamic_range_type,
        color_space,
        hdr_plus_flag,
    })
}

fn parse_cpi(data: &[u8], offset: usize) -> Result<EpMap> {
    let mut r = Reader::new(data);
    r.seek(offset)?;
    let len = r.read_u32()? as usize;
    if len < 2 {
        return Ok(EpMap::default());
    }
    let cpi_body_start = r.pos();
    let mut sub = r.subslice(cpi_body_start, len)?;

    let _reserved = sub.read_u8()?;
    let cpi_type = sub.read_u8()? & 0x0F;
    if cpi_type != 1 || sub.remaining() < 2 {
        return Ok(EpMap::default());
    }

    // All EP map sub-table offsets are relative to the start of the EP_map block.
    let ep_map_base = sub.pos();
    let _reserved2 = sub.read_u8()?;
    let num_pids = sub.read_u8()? as usize;

    struct HeaderEntry {
        pid: u16,
        ep_stream_type: u8,
        num_coarse: usize,
        num_fine: usize,
        table_rel_addr: usize,
    }

    let mut headers = Vec::with_capacity(num_pids);
    for _ in 0..num_pids {
        let pid = sub.read_u16()?;
        let b = sub.read_bytes(6)?;
        // 10 bits reserved, 4 bits ep_stream_type, 16 bits num_coarse, 18 bits num_fine.
        let ep_stream_type = (b[1] >> 2) & 0x0F;
        let num_coarse = ((usize::from(b[1] & 0x03)) << 14)
            | (usize::from(b[2]) << 6)
            | usize::from(b[3] >> 2);
        let num_fine = ((usize::from(b[3] & 0x03)) << 16)
            | (usize::from(b[4]) << 8)
            | usize::from(b[5]);
        let table_rel_addr = sub.read_u32()? as usize;
        headers.push(HeaderEntry {
            pid,
            ep_stream_type,
            num_coarse,
            num_fine,
            table_rel_addr,
        });
    }

    let mut entries = Vec::with_capacity(headers.len());
    for h in headers {
        let table_pos = ep_map_base
            .checked_add(h.table_rel_addr)
            .ok_or_else(|| Error::malformed("clpi: ep_map offset overflow"))?;
        sub.seek(table_pos)?;
        let fine_rel_addr = sub.read_u32()? as usize;

        // Sanity cap to prevent giant allocations on malformed counts.
        let max_coarse = sub.remaining() / 8;
        if h.num_coarse > max_coarse {
            return Err(Error::malformed("clpi: ep_coarse count exceeds section size"));
        }
        let mut coarse = Vec::with_capacity(h.num_coarse);
        for _ in 0..h.num_coarse {
            let w0 = sub.read_u32()?;
            let spn_ep = sub.read_u32()?;
            let ref_ep_fine_id = w0 >> 14;
            let pts_ep = (w0 & 0x3FFF) as u16;
            coarse.push(EpCoarse {
                ref_ep_fine_id,
                pts_ep,
                spn_ep,
            });
        }

        let fine_pos = table_pos
            .checked_add(fine_rel_addr)
            .ok_or_else(|| Error::malformed("clpi: ep_fine offset overflow"))?;
        sub.seek(fine_pos)?;
        let max_fine = sub.remaining() / 4;
        if h.num_fine > max_fine {
            return Err(Error::malformed("clpi: ep_fine count exceeds section size"));
        }
        let mut fine = Vec::with_capacity(h.num_fine);
        for _ in 0..h.num_fine {
            let w = sub.read_u32()?;
            fine.push(EpFine {
                is_angle_change_point: (w >> 31) != 0,
                i_end_position_offset: ((w >> 28) & 0x07) as u8,
                pts_ep: ((w >> 17) & 0x07FF) as u16,
                spn_ep: w & 0x0001_FFFF,
            });
        }

        entries.push(EpMapEntry {
            pid: h.pid,
            ep_stream_type: h.ep_stream_type,
            coarse,
            fine,
        });
    }

    Ok(EpMap { entries })
}
