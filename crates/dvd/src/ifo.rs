//! DVD-Video IFO parser (VMGI and VTSI, with `.BUP` fallback).
//!
//! All parsing is strictly bounds-checked and uses checked arithmetic so malformed or truncated
//! disc structures return `Error::Malformed` instead of panicking.

use mrr_core::{DiscFs, Error, Result, SECTOR};
use std::time::Duration;

const VMGI_MAGIC: &[u8; 12] = b"DVDVIDEO-VMG";
const VTSI_MAGIC: &[u8; 12] = b"DVDVIDEO-VTS";

/// Parsed `VIDEO_TS.IFO` (or `.BUP`).
#[derive(Clone, Debug)]
pub struct Vmgi {
    pub nr_of_title_sets: u16,
    pub titles: Vec<TtSrp>,
}

/// One entry in `TT_SRPT` (1-based title number is `index + 1`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TtSrp {
    pub title_nr: u32,
    /// Bit 6 of `pb_ty`: false = one sequential PGC, true = multi/random PGC.
    pub multi_pgc: bool,
    pub nr_of_angles: u8,
    pub nr_of_ptts: u16,
    pub title_set_nr: u8,
    pub vts_ttn: u8,
    pub title_set_sector: u32,
}

/// Parsed `VTS_XX_0.IFO` (or `.BUP`).
#[derive(Clone, Debug)]
pub struct Vtsi {
    pub video_attr: VideoAttr,
    pub audio_attrs: Vec<AudioAttr>,
    pub subp_attrs: Vec<SubpAttr>,
    /// Per-VTS-title PTT lists (0-indexed: index `vts_ttn - 1`).
    pub ptt_srpt: Vec<Vec<PttEntry>>,
    pub pgcs: Vec<PgciSrp>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoFormat {
    Ntsc,
    Pal,
}

impl VideoFormat {
    pub fn frame_rate(self) -> f64 {
        match self {
            Self::Ntsc => 30_000.0 / 1001.0,
            Self::Pal => 25.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AspectRatio {
    FourThree,
    SixteenNine,
    Other(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoAttr {
    pub mpeg_version: u8,
    pub format: VideoFormat,
    pub aspect: AspectRatio,
    pub permitted_df: u8,
    pub width: u32,
    pub height: u32,
    pub letterboxed: bool,
    pub film_mode: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioFormat {
    Ac3,
    Mpeg1,
    Mpeg2,
    Lpcm,
    Dts,
    Sdds,
    Unknown(u8),
}

impl AudioFormat {
    /// Base stream/substream ID in the VOB for stream number 0.
    pub fn base_stream_id(self) -> u8 {
        match self {
            Self::Ac3 => 0x80,
            Self::Dts => 0x88,
            Self::Sdds => 0x90,
            Self::Lpcm => 0xA0,
            Self::Mpeg1 | Self::Mpeg2 => 0xC0,
            Self::Unknown(_) => 0x80,
        }
    }

    pub fn codec_name(self) -> &'static str {
        match self {
            Self::Ac3 => "AC-3",
            Self::Mpeg1 => "MPEG-1 Audio",
            Self::Mpeg2 => "MPEG-2 Audio",
            Self::Lpcm => "LPCM",
            Self::Dts => "DTS",
            Self::Sdds => "SDDS",
            Self::Unknown(_) => "Unknown",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioAttr {
    pub format: AudioFormat,
    pub lang_code: Option<[u8; 2]>,
    pub channels: u8,
    pub sample_rate: u32,
    pub bits: u8,
    pub code_extension: u8,
    pub application_mode: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubpAttr {
    pub lang_code: Option<[u8; 2]>,
    pub code_extension: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PttEntry {
    pub pgcn: u16,
    pub pgn: u16,
}

#[derive(Clone, Debug)]
pub struct PgciSrp {
    /// Bit 7 set means entry PGC; bits 6..0 are the VTS title number (`vts_ttn`).
    pub entry_id: u8,
    pub pgc: Pgc,
}

impl PgciSrp {
    pub fn is_entry(&self) -> bool {
        (self.entry_id & 0x80) != 0
    }
    pub fn vts_ttn(&self) -> u8 {
        self.entry_id & 0x7F
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioControl {
    pub available: bool,
    pub stream_nr: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubpControl {
    pub available: bool,
    pub id_4_3: u8,
    pub id_wide: u8,
    pub id_letterbox: u8,
    pub id_pan_scan: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellPlayback {
    /// 0 = not in block, 1 = first cell, 2 = middle cell, 3 = last cell.
    pub block_mode: u8,
    /// 0 = normal, 1 = angle block.
    pub block_type: u8,
    pub seamless_play: bool,
    pub interleaved: bool,
    pub stc_discontinuity: bool,
    pub seamless_angle: bool,
    pub still_time: u8,
    /// 1-based index into `Pgc::cell_commands`, or 0 when this cell has no command.
    pub cell_cmd_nr: u8,
    pub playback_time: Duration,
    pub first_sector: u32,
    pub first_ilvu_end_sector: u32,
    pub last_vobu_start_sector: u32,
    pub last_sector: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellPosition {
    pub vob_id: u16,
    pub cell_id: u8,
}

#[derive(Clone, Debug)]
pub struct Pgc {
    pub nr_of_programs: u8,
    pub nr_of_cells: u8,
    pub playback_time: Duration,
    pub audio_control: [AudioControl; 8],
    pub subp_control: [SubpControl; 32],
    pub next_pgc_nr: u16,
    pub prev_pgc_nr: u16,
    pub goup_pgc_nr: u16,
    /// Raw 16-entry DVD palette: `(0, Y, Cr, Cb)` big-endian words.
    pub palette_ycbcr: [u32; 16],
    /// 16-entry RGB palette (`0x00RRGGBB`) for VobSub `.idx`.
    pub palette_rgb: [u32; 16],
    /// 1-based entry cell index for each program (length `nr_of_programs`).
    pub program_map: Vec<u8>,
    pub cells: Vec<CellPlayback>,
    pub cell_positions: Vec<CellPosition>,
    /// 8-byte DVD VM pre-commands from the PGC command table (empty if absent or malformed).
    pub pre_commands: Vec<[u8; 8]>,
    /// 8-byte DVD VM post-commands, run after the last cell.
    pub post_commands: Vec<[u8; 8]>,
    /// 8-byte DVD VM cell commands referenced by `CellPlayback::cell_cmd_nr` (1-based).
    pub cell_commands: Vec<[u8; 8]>,
}

/// Read an IFO file, falling back to `.BUP` if `.IFO` is missing or fails to parse.
pub fn read_ifo_with_bup<T>(
    fs: &mut dyn DiscFs,
    prefix: &str,
    stem: &str,
    parse: impl Fn(&[u8]) -> Result<T>,
) -> Result<T> {
    let ifo_path = join_video_ts(prefix, &format!("{stem}.IFO"));
    let bup_path = join_video_ts(prefix, &format!("{stem}.BUP"));

    let ifo_err = match fs.read(&ifo_path) {
        Ok(bytes) => match parse(&bytes) {
            Ok(val) => return Ok(val),
            Err(e) => e,
        },
        Err(e) => e,
    };

    if let Ok(bup_bytes) = fs.read(&bup_path)
        && let Ok(val) = parse(&bup_bytes)
    {
        log::warn!("parsed {bup_path} as fallback after {ifo_path} failed: {ifo_err}");
        return Ok(val);
    }

    Err(ifo_err)
}

pub fn join_video_ts(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}/{name}")
    }
}

/// Parse `VIDEO_TS.IFO` bytes.
pub fn parse_vmgi(data: &[u8]) -> Result<Vmgi> {
    if data.len() < 0x100 {
        return Err(Error::malformed("VMGI shorter than header"));
    }
    if &data[0..12] != VMGI_MAGIC {
        return Err(Error::malformed("VMGI missing DVDVIDEO-VMG signature"));
    }

    let nr_of_title_sets = be_u16(data, 0x3E)?;
    let tt_srpt_sector = be_u32(data, 0xC4)?;
    if tt_srpt_sector == 0 {
        return Err(Error::malformed("VMGI has no TT_SRPT"));
    }

    let tt_off = sector_offset(tt_srpt_sector, data.len(), "TT_SRPT")?;
    let nr_of_srpts = be_u16(data, tt_off)?;
    let last_byte = be_u32(data, tt_off + 4)? as usize;
    let table_end = tt_off
        .checked_add(last_byte)
        .and_then(|v| v.checked_add(1))
        .ok_or_else(|| Error::malformed("TT_SRPT size overflow"))?;
    let available_end = table_end.min(data.len());

    let entries_start = tt_off + 8;
    let max_entries = available_end.saturating_sub(entries_start) / 12;
    if usize::from(nr_of_srpts) > max_entries {
        return Err(Error::malformed("TT_SRPT truncated"));
    }

    let mut titles = Vec::with_capacity(usize::from(nr_of_srpts));
    for i in 0..usize::from(nr_of_srpts) {
        let base = entries_start + i * 12;
        let pb_ty = data[base];
        let nr_of_angles = data[base + 1];
        let nr_of_ptts = be_u16(data, base + 2)?;
        let title_set_nr = data[base + 6];
        let vts_ttn = data[base + 7];
        let title_set_sector = be_u32(data, base + 8)?;

        titles.push(TtSrp {
            title_nr: (i as u32) + 1,
            multi_pgc: (pb_ty & 0x40) != 0,
            nr_of_angles: nr_of_angles.max(1),
            nr_of_ptts,
            title_set_nr,
            vts_ttn,
            title_set_sector,
        });
    }

    Ok(Vmgi { nr_of_title_sets, titles })
}

/// Parse `VTS_XX_0.IFO` bytes.
pub fn parse_vtsi(data: &[u8]) -> Result<Vtsi> {
    if data.len() < 0x316 {
        return Err(Error::malformed("VTSI shorter than attribute table"));
    }
    if &data[0..12] != VTSI_MAGIC {
        return Err(Error::malformed("VTSI missing DVDVIDEO-VTS signature"));
    }

    let vts_ptt_srpt_sector = be_u32(data, 0xC8)?;
    let vts_pgcit_sector = be_u32(data, 0xCC)?;

    let video_attr = parse_video_attr(data[0x200], data[0x201]);

    let nr_audio = usize::from(data[0x203]).min(8);
    let mut audio_attrs = Vec::with_capacity(nr_audio);
    for i in 0..nr_audio {
        let off = 0x204 + i * 8;
        audio_attrs.push(parse_audio_attr(&data[off..off + 8]));
    }

    let nr_subp = usize::from(data[0x255]).min(32);
    let mut subp_attrs = Vec::with_capacity(nr_subp);
    for i in 0..nr_subp {
        let off = 0x256 + i * 6;
        subp_attrs.push(parse_subp_attr(&data[off..off + 6]));
    }

    let ptt_srpt = if vts_ptt_srpt_sector != 0 {
        parse_vts_ptt_srpt(data, vts_ptt_srpt_sector)?
    } else {
        Vec::new()
    };

    let pgcs = if vts_pgcit_sector != 0 {
        parse_vts_pgcit(data, vts_pgcit_sector, video_attr.format)?
    } else {
        Vec::new()
    };

    Ok(Vtsi { video_attr, audio_attrs, subp_attrs, ptt_srpt, pgcs })
}

pub fn parse_video_attr(b0: u8, b1: u8) -> VideoAttr {
    let mpeg_version = (b0 >> 6) & 0x03;
    let format = match (b0 >> 4) & 0x03 {
        1 => VideoFormat::Pal,
        _ => VideoFormat::Ntsc,
    };
    let aspect = match (b0 >> 2) & 0x03 {
        0 => AspectRatio::FourThree,
        3 => AspectRatio::SixteenNine,
        other => AspectRatio::Other(other),
    };
    let permitted_df = b0 & 0x03;

    let picture_size = (b1 >> 2) & 0x03;
    let letterboxed = (b1 & 0x02) != 0;
    let film_mode = (b1 & 0x01) != 0;

    let (width, height) = match (format, picture_size) {
        (VideoFormat::Ntsc, 0) => (720, 480),
        (VideoFormat::Ntsc, 1) => (704, 480),
        (VideoFormat::Ntsc, 2) => (352, 480),
        (VideoFormat::Ntsc, _) => (352, 240),
        (VideoFormat::Pal, 0) => (720, 576),
        (VideoFormat::Pal, 1) => (704, 576),
        (VideoFormat::Pal, 2) => (352, 576),
        (VideoFormat::Pal, _) => (352, 288),
    };

    VideoAttr {
        mpeg_version,
        format,
        aspect,
        permitted_df,
        width,
        height,
        letterboxed,
        film_mode,
    }
}

pub fn parse_audio_attr(bytes: &[u8]) -> AudioAttr {
    let b0 = bytes[0];
    let b1 = bytes[1];
    let format = match (b0 >> 5) & 0x07 {
        0 => AudioFormat::Ac3,
        2 => AudioFormat::Mpeg1,
        3 => AudioFormat::Mpeg2,
        4 => AudioFormat::Lpcm,
        6 => AudioFormat::Dts,
        7 => AudioFormat::Sdds,
        other => AudioFormat::Unknown(other),
    };
    let lang_type = (b0 >> 2) & 0x03;
    let application_mode = b0 & 0x03;

    let quantization = (b1 >> 6) & 0x03;
    let sample_rate = if ((b1 >> 4) & 0x03) == 1 { 96_000 } else { 48_000 };
    let channels = (b1 & 0x07) + 1;

    let bits = if format == AudioFormat::Lpcm {
        match quantization {
            0 => 16,
            1 => 20,
            2 => 24,
            _ => 16,
        }
    } else {
        0
    };

    let lang_code = if lang_type == 1 {
        valid_lang_pair(bytes[2], bytes[3])
    } else {
        None
    };

    AudioAttr {
        format,
        lang_code,
        channels,
        sample_rate,
        bits,
        code_extension: bytes[5],
        application_mode,
    }
}

pub fn parse_subp_attr(bytes: &[u8]) -> SubpAttr {
    let subp_type = bytes[0] & 0x03;
    let lang_code = if subp_type == 1 {
        valid_lang_pair(bytes[2], bytes[3])
    } else {
        None
    };
    SubpAttr { lang_code, code_extension: bytes[5] }
}

fn valid_lang_pair(a: u8, b: u8) -> Option<[u8; 2]> {
    if a.is_ascii_alphabetic() && b.is_ascii_alphabetic() {
        Some([a.to_ascii_lowercase(), b.to_ascii_lowercase()])
    } else {
        None
    }
}

fn parse_vts_ptt_srpt(data: &[u8], sector: u32) -> Result<Vec<Vec<PttEntry>>> {
    let base = sector_offset(sector, data.len(), "VTS_PTT_SRPT")?;
    let nr_titles = usize::from(be_u16(data, base)?);
    let last_byte = be_u32(data, base + 4)? as usize;
    let table_len = last_byte
        .checked_add(1)
        .ok_or_else(|| Error::malformed("VTS_PTT_SRPT last_byte overflow"))?;
    let table_end = base
        .checked_add(table_len)
        .ok_or_else(|| Error::malformed("VTS_PTT_SRPT end overflow"))?;
    if table_end > data.len() {
        return Err(Error::malformed("VTS_PTT_SRPT truncated"));
    }

    let offsets_end = base
        .checked_add(8)
        .and_then(|v| v.checked_add(nr_titles.checked_mul(4)?))
        .ok_or_else(|| Error::malformed("VTS_PTT_SRPT offsets overflow"))?;
    if offsets_end > table_end {
        return Err(Error::malformed("VTS_PTT_SRPT offset table truncated"));
    }

    let mut offsets = Vec::with_capacity(nr_titles);
    for i in 0..nr_titles {
        offsets.push(be_u32(data, base + 8 + i * 4)? as usize);
    }

    let mut result = Vec::with_capacity(nr_titles);
    for i in 0..nr_titles {
        let start = offsets[i];
        if start >= table_len {
            result.push(Vec::new());
            continue;
        }
        // Standard IFOs lay TTU entries out in order; guard against non-monotonic offsets.
        let end = offsets
            .get(i + 1)
            .copied()
            .filter(|&next| next > start && next <= table_len)
            .unwrap_or(table_len);
        let count = (end - start) / 4;
        let mut entries = Vec::with_capacity(count);
        for j in 0..count {
            let off = base + start + j * 4;
            let pgcn = be_u16(data, off)?;
            let pgn = be_u16(data, off + 2)?;
            entries.push(PttEntry { pgcn, pgn });
        }
        result.push(entries);
    }

    Ok(result)
}

fn parse_vts_pgcit(data: &[u8], sector: u32, fallback_fmt: VideoFormat) -> Result<Vec<PgciSrp>> {
    let base = sector_offset(sector, data.len(), "VTS_PGCIT")?;
    let nr_srps = usize::from(be_u16(data, base)?);
    let last_byte = be_u32(data, base + 4)? as usize;
    let table_len = last_byte
        .checked_add(1)
        .ok_or_else(|| Error::malformed("VTS_PGCIT last_byte overflow"))?;
    let table_end = base
        .checked_add(table_len)
        .ok_or_else(|| Error::malformed("VTS_PGCIT end overflow"))?;
    if table_end > data.len() {
        return Err(Error::malformed("VTS_PGCIT truncated"));
    }

    let srp_end = base
        .checked_add(8)
        .and_then(|v| v.checked_add(nr_srps.checked_mul(8)?))
        .ok_or_else(|| Error::malformed("VTS_PGCIT srp overflow"))?;
    if srp_end > table_end {
        return Err(Error::malformed("VTS_PGCIT search pointers truncated"));
    }

    let mut pgcs = Vec::with_capacity(nr_srps);
    for i in 0..nr_srps {
        let srp_off = base + 8 + i * 8;
        let entry_id = data[srp_off];
        let pgc_rel = be_u32(data, srp_off + 4)? as usize;
        let pgc_off = base
            .checked_add(pgc_rel)
            .ok_or_else(|| Error::malformed("PGC offset overflow"))?;
        let pgc = parse_pgc(data, pgc_off, fallback_fmt)?;
        pgcs.push(PgciSrp { entry_id, pgc });
    }

    Ok(pgcs)
}

fn parse_pgc(data: &[u8], off: usize, fallback_fmt: VideoFormat) -> Result<Pgc> {
    let header_end = off
        .checked_add(236)
        .ok_or_else(|| Error::malformed("PGC header overflow"))?;
    if header_end > data.len() {
        return Err(Error::malformed("PGC header truncated"));
    }

    let nr_of_programs = data[off + 2];
    let nr_of_cells = data[off + 3];
    let playback_time = parse_dvd_time(&data[off + 4..off + 8], fallback_fmt);

    let mut audio_control = [AudioControl { available: false, stream_nr: 0 }; 8];
    for (i, slot) in audio_control.iter_mut().enumerate() {
        let raw = be_u16(data, off + 0x0C + i * 2)?;
        *slot = AudioControl {
            available: (raw & 0x8000) != 0,
            stream_nr: ((raw >> 8) & 0x07) as u8,
        };
    }

    let mut subp_control = [SubpControl {
        available: false,
        id_4_3: 0,
        id_wide: 0,
        id_letterbox: 0,
        id_pan_scan: 0,
    }; 32];
    for (i, slot) in subp_control.iter_mut().enumerate() {
        let raw = be_u32(data, off + 0x1C + i * 4)?;
        *slot = SubpControl {
            available: (raw & 0x8000_0000) != 0,
            id_4_3: ((raw >> 24) & 0x1F) as u8,
            id_wide: ((raw >> 16) & 0x1F) as u8,
            id_letterbox: ((raw >> 8) & 0x1F) as u8,
            id_pan_scan: (raw & 0x1F) as u8,
        };
    }

    let next_pgc_nr = be_u16(data, off + 0x9C)?;
    let prev_pgc_nr = be_u16(data, off + 0x9E)?;
    let goup_pgc_nr = be_u16(data, off + 0xA0)?;

    let mut palette_ycbcr = [0u32; 16];
    let mut palette_rgb = [0u32; 16];
    for i in 0..16 {
        let entry = be_u32(data, off + 0xA4 + i * 4)?;
        palette_ycbcr[i] = entry;
        palette_rgb[i] = ycbcr_to_rgb(entry);
    }

    let command_table_offset = usize::from(be_u16(data, off + 0xE4)?);
    let program_map_offset = usize::from(be_u16(data, off + 0xE6)?);
    let cell_playback_offset = usize::from(be_u16(data, off + 0xE8)?);
    let cell_position_offset = usize::from(be_u16(data, off + 0xEA)?);

    let [pre_commands, post_commands, cell_commands] = parse_pgc_commands(data, off, command_table_offset);

    let program_map = if nr_of_programs > 0 && program_map_offset != 0 {
        let start = off
            .checked_add(program_map_offset)
            .ok_or_else(|| Error::malformed("PGC program map overflow"))?;
        let end = start
            .checked_add(usize::from(nr_of_programs))
            .ok_or_else(|| Error::malformed("PGC program map end overflow"))?;
        if end > data.len() {
            return Err(Error::malformed("PGC program map truncated"));
        }
        data[start..end].to_vec()
    } else {
        Vec::new()
    };

    let cells = if nr_of_cells > 0 && cell_playback_offset != 0 {
        let start = off
            .checked_add(cell_playback_offset)
            .ok_or_else(|| Error::malformed("PGC cell playback overflow"))?;
        let byte_len = usize::from(nr_of_cells) * 24;
        let end = start
            .checked_add(byte_len)
            .ok_or_else(|| Error::malformed("PGC cell playback end overflow"))?;
        if end > data.len() {
            return Err(Error::malformed("PGC cell playback table truncated"));
        }
        let mut out = Vec::with_capacity(usize::from(nr_of_cells));
        for i in 0..usize::from(nr_of_cells) {
            let c = start + i * 24;
            let flags = data[c];
            out.push(CellPlayback {
                block_mode: (flags >> 6) & 0x03,
                block_type: (flags >> 4) & 0x03,
                seamless_play: (flags & 0x08) != 0,
                interleaved: (flags & 0x04) != 0,
                stc_discontinuity: (flags & 0x02) != 0,
                seamless_angle: (flags & 0x01) != 0,
                still_time: data[c + 2],
                cell_cmd_nr: data[c + 3],
                playback_time: parse_dvd_time(&data[c + 4..c + 8], fallback_fmt),
                first_sector: be_u32(data, c + 8)?,
                first_ilvu_end_sector: be_u32(data, c + 12)?,
                last_vobu_start_sector: be_u32(data, c + 16)?,
                last_sector: be_u32(data, c + 20)?,
            });
        }
        out
    } else {
        Vec::new()
    };

    let cell_positions = if nr_of_cells > 0 && cell_position_offset != 0 {
        let start = off
            .checked_add(cell_position_offset)
            .ok_or_else(|| Error::malformed("PGC cell position overflow"))?;
        let byte_len = usize::from(nr_of_cells) * 4;
        let end = start
            .checked_add(byte_len)
            .ok_or_else(|| Error::malformed("PGC cell position end overflow"))?;
        if end > data.len() {
            return Err(Error::malformed("PGC cell position table truncated"));
        }
        let mut out = Vec::with_capacity(usize::from(nr_of_cells));
        for i in 0..usize::from(nr_of_cells) {
            let c = start + i * 4;
            out.push(CellPosition {
                vob_id: be_u16(data, c)?,
                cell_id: data[c + 3],
            });
        }
        out
    } else {
        Vec::new()
    };

    Ok(Pgc {
        nr_of_programs,
        nr_of_cells,
        playback_time,
        audio_control,
        subp_control,
        next_pgc_nr,
        prev_pgc_nr,
        goup_pgc_nr,
        palette_ycbcr,
        palette_rgb,
        program_map,
        cells,
        cell_positions,
        pre_commands,
        post_commands,
        cell_commands,
    })
}

/// Parse the PGC command table (`PGC_CMDT`), extracting pre-, post- and cell commands.
/// Degrades gracefully to empty lists if a disc carries a truncated/malformed command table.
fn parse_pgc_commands(data: &[u8], pgc_off: usize, cmd_rel: usize) -> [Vec<[u8; 8]>; 3] {
    if cmd_rel == 0 {
        return Default::default();
    }
    let Some(start) = pgc_off.checked_add(cmd_rel) else {
        return Default::default();
    };
    if start.checked_add(8).is_none_or(|end| end > data.len()) {
        return Default::default();
    }
    let nr_pre = usize::from(u16::from_be_bytes([data[start], data[start + 1]]));
    let nr_post = usize::from(u16::from_be_bytes([data[start + 2], data[start + 3]]));
    let nr_cell = usize::from(u16::from_be_bytes([data[start + 4], data[start + 5]]));
    let end_addr = usize::from(u16::from_be_bytes([data[start + 6], data[start + 7]]));
    let table_end = start
        .checked_add(end_addr)
        .and_then(|v| v.checked_add(1))
        .unwrap_or(data.len())
        .min(data.len());

    let read_cmds = |offset: usize, count: usize| -> Vec<[u8; 8]> {
        let avail = table_end.saturating_sub(offset) / 8;
        let n = count.min(avail);
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let mut cmd = [0u8; 8];
            cmd.copy_from_slice(&data[offset + i * 8..offset + (i + 1) * 8]);
            out.push(cmd);
        }
        out
    };

    let pre_off = start + 8;
    let pre_commands = read_cmds(pre_off, nr_pre);
    let post_off = pre_off.saturating_add(nr_pre.saturating_mul(8));
    let post_commands = read_cmds(post_off, nr_post);
    let cell_off = post_off.saturating_add(nr_post.saturating_mul(8));
    let cell_commands = read_cmds(cell_off, nr_cell);
    [pre_commands, post_commands, cell_commands]
}

/// Decode a 4-byte DVD BCD timestamp (`HH MM SS FF` with frame rate in top 2 bits of `FF`).
pub fn parse_dvd_time(bytes: &[u8], fallback_fmt: VideoFormat) -> Duration {
    if bytes.len() < 4 {
        return Duration::ZERO;
    }
    let Some(hours) = decode_bcd(bytes[0]) else {
        return Duration::ZERO;
    };
    let Some(minutes) = decode_bcd(bytes[1]) else {
        return Duration::ZERO;
    };
    let Some(seconds) = decode_bcd(bytes[2]) else {
        return Duration::ZERO;
    };
    let fps_code = (bytes[3] >> 6) & 0x03;
    let Some(frames) = decode_bcd(bytes[3] & 0x3F) else {
        return Duration::ZERO;
    };

    let whole_secs = u64::from(hours) * 3600 + u64::from(minutes) * 60 + u64::from(seconds);
    let fps = match fps_code {
        1 => 25.0,
        3 => 30_000.0 / 1001.0,
        _ => fallback_fmt.frame_rate(),
    };
    let frame_nanos = ((f64::from(frames) / fps) * 1_000_000_000.0).round() as u64;
    Duration::from_secs(whole_secs) + Duration::from_nanos(frame_nanos)
}

fn decode_bcd(b: u8) -> Option<u32> {
    let hi = b >> 4;
    let lo = b & 0x0F;
    if hi > 9 || lo > 9 {
        return None;
    }
    Some(u32::from(hi) * 10 + u32::from(lo))
}

/// Convert a DVD PGC palette entry (`0x00_YY_Cr_Cb`) to 24-bit RGB (`0x00_RR_GG_BB`, ITU-R BT.601).
pub fn ycbcr_to_rgb(entry: u32) -> u32 {
    let y = ((entry >> 16) & 0xFF) as i32;
    let cr = ((entry >> 8) & 0xFF) as i32;
    let cb = (entry & 0xFF) as i32;
    if y == 0 && cr == 0 && cb == 0 {
        return 0;
    }
    let y_s = 1.164 * f64::from(y - 16);
    let cr_s = f64::from(cr - 128);
    let cb_s = f64::from(cb - 128);

    let r = (y_s + 1.596 * cr_s).round().clamp(0.0, 255.0) as u32;
    let g = (y_s - 0.813 * cr_s - 0.391 * cb_s).round().clamp(0.0, 255.0) as u32;
    let b = (y_s + 2.018 * cb_s).round().clamp(0.0, 255.0) as u32;
    (r << 16) | (g << 8) | b
}

/// Human-readable description of a DVD audio `code_extension` (SPRM 17).
pub fn audio_code_ext_info(ext: u8) -> (bool, &'static str) {
    match ext {
        2 => (false, "Visually impaired"),
        3 => (true, "Director's comments"),
        4 => (true, "Alternate director's comments"),
        _ => (false, ""),
    }
}

/// Human-readable description and flags of a DVD subpicture `code_extension` (SPRM 19).
/// Returns `(forced, commentary, note)`.
pub fn subp_code_ext_info(ext: u8) -> (bool, bool, &'static str) {
    match ext {
        2 => (false, false, "Large"),
        3 => (false, false, "Children"),
        5 => (false, false, "Hearing impaired"),
        6 => (false, false, "Hearing impaired (large)"),
        7 => (false, false, "Hearing impaired (children)"),
        9 => (true, false, "Forced"),
        13 => (false, true, "Director's comments"),
        14 => (false, true, "Director's comments (large)"),
        15 => (false, true, "Director's comments (children)"),
        _ => (false, false, ""),
    }
}

fn sector_offset(sector: u32, len: usize, name: &str) -> Result<usize> {
    let off = (sector as usize)
        .checked_mul(SECTOR)
        .ok_or_else(|| Error::malformed(format!("{name} sector offset overflow")))?;
    if off.checked_add(8).is_none_or(|end| end > len) {
        return Err(Error::malformed(format!("{name} starts past end of IFO")));
    }
    Ok(off)
}

fn be_u16(data: &[u8], off: usize) -> Result<u16> {
    let slice = data
        .get(off..off + 2)
        .ok_or_else(|| Error::malformed("unexpected end of IFO"))?;
    Ok(u16::from_be_bytes([slice[0], slice[1]]))
}

fn be_u32(data: &[u8], off: usize) -> Result<u32> {
    let slice = data
        .get(off..off + 4)
        .ok_or_else(|| Error::malformed("unexpected end of IFO"))?;
    Ok(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}
