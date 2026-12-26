//! Parser for `BDMV/PLAYLIST/*.mpls` Movie Playlist files.

use crate::parse::{Reader, duration_45k, normalize_lang};
use mrr_core::{Error, Result};
use std::collections::HashMap;

/// Parsed `.mpls` playlist file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Playlist {
    pub version: String,
    pub playback_type: u8,
    pub playback_count: u16,
    pub play_items: Vec<PlayItem>,
    pub sub_paths: Vec<SubPath>,
    pub marks: Vec<PlayListMark>,
}

impl Playlist {
    /// Total duration across all play items in 45 kHz ticks.
    pub fn duration_45k(&self) -> u64 {
        self.play_items
            .iter()
            .map(|item| u64::from(item.duration_45k()))
            .sum()
    }

    /// Maximum angle count across all play items (at least 1).
    pub fn angle_count(&self) -> u8 {
        self.play_items
            .iter()
            .map(|item| item.angle_count())
            .max()
            .unwrap_or(1)
    }

    /// True if the playlist merely loops the same clip(s) many times (e.g. menu backgrounds
    /// or anti-rip decoy playlists).
    pub fn is_looping(&self) -> bool {
        let n = self.play_items.len();
        if n < 4 {
            return false;
        }
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for item in &self.play_items {
            *counts.entry(item.clip_id.as_str()).or_insert(0) += 1;
        }
        let unique = counts.len();
        let max_count = counts.values().copied().max().unwrap_or(0);

        // Pure single-clip loop (4+ copies of the exact same clip).
        if unique == 1 {
            return true;
        }
        // Two-clip alternating loop (e.g. A,B,A,B,A,B,A,B).
        if unique <= 2 && n >= 8 {
            return true;
        }
        // Single clip dominating >= 80% of a 6+ item playlist (e.g. intro + 20x loop).
        if n >= 6 && max_count >= 5 && max_count * 5 >= n * 4 {
            return true;
        }
        false
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionCondition {
    NonSeamless,
    SeamlessDifferentStc,
    SeamlessSameStc,
    Other(u8),
}

impl ConnectionCondition {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::NonSeamless,
            5 => Self::SeamlessDifferentStc,
            6 => Self::SeamlessSameStc,
            other => Self::Other(other),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AngleClip {
    pub clip_id: String,
    pub codec_id: String,
    pub stc_id: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayItem {
    /// 5-character clip name (e.g. `"00055"` for `00055.m2ts`).
    pub clip_id: String,
    /// 4-character codec id (usually `"M2TS"`).
    pub codec_id: String,
    pub is_multi_angle: bool,
    pub connection_condition: ConnectionCondition,
    pub stc_id: u8,
    /// Start presentation time in 45 kHz ticks.
    pub in_time: u32,
    /// End presentation time in 45 kHz ticks.
    pub out_time: u32,
    pub still_mode: u8,
    pub still_time: u16,
    /// Extra angles (angle 2..N); angle 1 is `clip_id`.
    pub extra_angles: Vec<AngleClip>,
    pub stn: StnTable,
}

impl PlayItem {
    pub fn duration_45k(&self) -> u32 {
        duration_45k(self.in_time, self.out_time)
    }

    pub fn angle_count(&self) -> u8 {
        if self.is_multi_angle {
            1u8.saturating_add(self.extra_angles.len().min(u8::MAX as usize) as u8)
        } else {
            1
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StnTable {
    pub primary_video: Vec<StnStream>,
    pub primary_audio: Vec<StnStream>,
    pub pg: Vec<StnStream>,
    pub ig: Vec<StnStream>,
    pub secondary_audio: Vec<StnStream>,
    pub secondary_video: Vec<StnStream>,
    pub pip_pg: Vec<StnStream>,
    pub dv: Vec<StnStream>,
}

impl StnTable {
    /// All elementary stream PIDs in this STN table that belong to the main transport stream
    /// (excludes Interactive Graphics menus).
    pub fn media_streams(&self) -> impl Iterator<Item = (&StnStream, StreamRole)> {
        self.primary_video
            .iter()
            .map(|s| (s, StreamRole::PrimaryVideo))
            .chain(self.dv.iter().map(|s| (s, StreamRole::DolbyVision)))
            .chain(self.secondary_video.iter().map(|s| (s, StreamRole::SecondaryVideo)))
            .chain(self.primary_audio.iter().map(|s| (s, StreamRole::PrimaryAudio)))
            .chain(self.secondary_audio.iter().map(|s| (s, StreamRole::SecondaryAudio)))
            .chain(self.pg.iter().map(|s| (s, StreamRole::Subtitle)))
            .chain(self.pip_pg.iter().map(|s| (s, StreamRole::PipSubtitle)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamRole {
    PrimaryVideo,
    DolbyVision,
    SecondaryVideo,
    PrimaryAudio,
    SecondaryAudio,
    Subtitle,
    PipSubtitle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamEntryType {
    PlayItem,
    SubPath { sub_path_id: u8, sub_clip_id: u8 },
    InMuxSubPath { sub_path_id: u8 },
    Unknown(u8),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StnStream {
    pub entry_type: StreamEntryType,
    pub pid: u16,
    pub coding_type: u8,
    /// Video format (`bd_video_format_e`) or audio format (`bd_audio_format_e`).
    pub format: u8,
    /// Video frame rate (`bd_video_rate_e`) or audio sample rate (`bd_audio_rate_e`).
    pub rate: u8,
    /// Text subtitle character encoding (`bd_char_code_e`).
    pub char_code: u8,
    /// Normalized ISO 639-2 language code (empty if none/undetermined).
    pub lang: String,
    /// Raw 3-byte language code as written on disc.
    pub raw_lang: [u8; 3],
    /// HEVC dynamic range type: 0 = SDR, 1 = HDR10, 2 = Dolby Vision.
    pub dynamic_range_type: u8,
    /// HEVC colour space: 1 = BT.709, 2 = BT.2020.
    pub color_space: u8,
    pub cr_flag: bool,
    pub hdr_plus_flag: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubPath {
    pub subpath_type: u8,
    pub is_repeat: bool,
    pub items: Vec<SubPlayItem>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubPlayItem {
    pub clip_id: String,
    pub codec_id: String,
    pub stc_id: u8,
    pub in_time: u32,
    pub out_time: u32,
    pub sync_play_item_id: u16,
    pub sync_start_pts: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkType {
    Entry,
    Link,
    Other(u8),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayListMark {
    pub mark_type: MarkType,
    pub play_item_id: u16,
    /// Mark presentation time in 45 kHz ticks within `play_item_id`.
    pub time_stamp: u32,
    pub entry_es_pid: u16,
    pub duration: u32,
}

/// Parse a Blu-ray `.mpls` playlist file.
pub fn parse_mpls(data: &[u8]) -> Result<Playlist> {
    let mut r = Reader::new(data);
    let magic = r.read_bytes(4)?;
    if magic != b"MPLS" {
        return Err(Error::malformed("mpls: missing MPLS header"));
    }
    let version = r.read_ascii(4)?;
    if !matches!(version.as_str(), "0100" | "0200" | "0300") {
        return Err(Error::malformed(format!(
            "mpls: unsupported version {version:?}"
        )));
    }

    let playlist_start = r.read_u32()? as usize;
    let mark_start = r.read_u32()? as usize;
    let _ext_start = r.read_u32()?;
    // Reserved 20 bytes complete the 40-byte header.
    r.skip(20)?;

    let (playback_type, playback_count) = parse_app_info_playlist(&mut r)?;
    let (play_items, sub_paths) = parse_playlist_section(data, playlist_start)?;
    let marks = if mark_start != 0 {
        parse_marks_section(data, mark_start)?
    } else {
        Vec::new()
    };

    Ok(Playlist {
        version,
        playback_type,
        playback_count,
        play_items,
        sub_paths,
        marks,
    })
}

fn parse_app_info_playlist(r: &mut Reader<'_>) -> Result<(u8, u16)> {
    if r.remaining() < 4 {
        return Ok((1, 0));
    }
    let len = r.read_u32()? as usize;
    let mut sub = r.subslice(r.pos(), len)?;
    r.skip(len)?;
    if sub.remaining() < 4 {
        return Ok((1, 0));
    }
    let _reserved = sub.read_u8()?;
    let playback_type = sub.read_u8()?;
    let playback_count = sub.read_u16()?;
    Ok((playback_type, playback_count))
}

fn parse_playlist_section(data: &[u8], offset: usize) -> Result<(Vec<PlayItem>, Vec<SubPath>)> {
    let mut r = Reader::new(data);
    r.seek(offset)?;
    let len = r.read_u32()? as usize;
    let mut sub = r.subslice(r.pos(), len)?;

    let _reserved = sub.read_u16()?;
    let num_play_items = sub.read_u16()? as usize;
    let num_sub_paths = sub.read_u16()? as usize;

    let mut play_items = Vec::with_capacity(num_play_items.min(1024));
    for _ in 0..num_play_items {
        play_items.push(parse_play_item(&mut sub)?);
    }

    let mut sub_paths = Vec::with_capacity(num_sub_paths.min(256));
    for _ in 0..num_sub_paths {
        if sub.remaining() < 4 {
            break;
        }
        sub_paths.push(parse_sub_path(&mut sub)?);
    }

    Ok((play_items, sub_paths))
}

fn parse_play_item(r: &mut Reader<'_>) -> Result<PlayItem> {
    let len = r.read_u16()? as usize;
    let mut sub = r.subslice(r.pos(), len)?;
    r.skip(len)?;

    let clip_id = sub.read_ascii(5)?;
    let codec_id = sub.read_ascii(4)?;
    let flags = sub.read_u16()?;
    let is_multi_angle = (flags & 0x0010) != 0;
    let connection_condition = ConnectionCondition::from_u8((flags & 0x000F) as u8);
    let stc_id = sub.read_u8()?;
    let in_time = sub.read_u32()?;
    let out_time = sub.read_u32()?;
    // Skip 8-byte UO mask + 1-byte random access flag.
    sub.skip(9)?;
    let still_mode = sub.read_u8()?;
    let still_time = sub.read_u16()?;

    let mut extra_angles = Vec::new();
    if is_multi_angle {
        let num_angles = sub.read_u8()?;
        let _angle_flags = sub.read_u8()?;
        let extra = num_angles.saturating_sub(1) as usize;
        extra_angles.reserve(extra);
        for _ in 0..extra {
            let a_clip = sub.read_ascii(5)?;
            let a_codec = sub.read_ascii(4)?;
            let a_stc = sub.read_u8()?;
            extra_angles.push(AngleClip {
                clip_id: a_clip,
                codec_id: a_codec,
                stc_id: a_stc,
            });
        }
    }

    let stn = if sub.remaining() >= 2 {
        parse_stn_table(&mut sub)?
    } else {
        StnTable::default()
    };

    Ok(PlayItem {
        clip_id,
        codec_id,
        is_multi_angle,
        connection_condition,
        stc_id,
        in_time,
        out_time,
        still_mode,
        still_time,
        extra_angles,
        stn,
    })
}

fn parse_stn_table(r: &mut Reader<'_>) -> Result<StnTable> {
    let len = r.read_u16()? as usize;
    if len == 0 {
        return Ok(StnTable::default());
    }
    let mut sub = r.subslice(r.pos(), len)?;
    r.skip(len)?;

    let _reserved = sub.read_u16()?;
    let num_video = sub.read_u8()? as usize;
    let num_audio = sub.read_u8()? as usize;
    let num_pg = sub.read_u8()? as usize;
    let num_ig = sub.read_u8()? as usize;
    let num_sec_audio = sub.read_u8()? as usize;
    let num_sec_video = sub.read_u8()? as usize;
    let num_pip_pg = sub.read_u8()? as usize;
    let num_dv = sub.read_u8()? as usize;
    sub.skip(4)?;

    let mut stn = StnTable::default();
    for _ in 0..num_video {
        stn.primary_video.push(parse_stn_stream(&mut sub)?);
    }
    for _ in 0..num_audio {
        stn.primary_audio.push(parse_stn_stream(&mut sub)?);
    }
    for _ in 0..num_pg {
        stn.pg.push(parse_stn_stream(&mut sub)?);
    }
    for _ in 0..num_ig {
        stn.ig.push(parse_stn_stream(&mut sub)?);
    }
    for _ in 0..num_sec_audio {
        let s = parse_stn_stream(&mut sub)?;
        skip_secondary_ref_list(&mut sub)?;
        stn.secondary_audio.push(s);
    }
    for _ in 0..num_sec_video {
        let s = parse_stn_stream(&mut sub)?;
        skip_secondary_ref_list(&mut sub)?;
        skip_secondary_ref_list(&mut sub)?;
        stn.secondary_video.push(s);
    }
    for _ in 0..num_pip_pg {
        stn.pip_pg.push(parse_stn_stream(&mut sub)?);
    }
    for _ in 0..num_dv {
        if sub.remaining() < 2 {
            break;
        }
        stn.dv.push(parse_stn_stream(&mut sub)?);
    }
    Ok(stn)
}

/// Secondary audio/video stream entries carry 16-bit-aligned lists of referenced stream IDs.
fn skip_secondary_ref_list(r: &mut Reader<'_>) -> Result<()> {
    let count = r.read_u8()? as usize;
    let _reserved = r.read_u8()?;
    let padded = count + (count % 2);
    r.skip(padded)
}

fn parse_stn_stream(r: &mut Reader<'_>) -> Result<StnStream> {
    // 1. Stream entry (PID and path reference).
    let entry_len = r.read_u8()? as usize;
    let mut entry = r.subslice(r.pos(), entry_len)?;
    r.skip(entry_len)?;

    let stream_type = entry.read_u8()?;
    let (entry_type, pid) = match stream_type {
        1 => {
            let pid = entry.read_u16()?;
            (StreamEntryType::PlayItem, pid)
        }
        2 => {
            let sub_path_id = entry.read_u8()?;
            let sub_clip_id = entry.read_u8()?;
            let pid = entry.read_u16()?;
            (StreamEntryType::SubPath { sub_path_id, sub_clip_id }, pid)
        }
        3 | 4 => {
            let sub_path_id = entry.read_u8()?;
            let pid = entry.read_u16()?;
            (StreamEntryType::InMuxSubPath { sub_path_id }, pid)
        }
        other => (StreamEntryType::Unknown(other), 0),
    };

    // 2. Stream attributes (coding type, format, rate, language, UHD HDR flags).
    let attr_len = r.read_u8()? as usize;
    let mut attr = r.subslice(r.pos(), attr_len)?;
    r.skip(attr_len)?;

    let coding_type = attr.read_u8()?;
    let mut format = 0u8;
    let mut rate = 0u8;
    let mut char_code = 0u8;
    let mut raw_lang = [0u8; 3];
    let mut dynamic_range_type = 0u8;
    let mut color_space = 0u8;
    let mut cr_flag = false;
    let mut hdr_plus_flag = false;

    match coding_type {
        0x01 | 0x02 | 0x1B | 0x20 | 0xEA => {
            if attr.remaining() >= 1 {
                let b = attr.read_u8()?;
                format = b >> 4;
                rate = b & 0x0F;
            }
        }
        0x24 => {
            if attr.remaining() >= 1 {
                let b = attr.read_u8()?;
                format = b >> 4;
                rate = b & 0x0F;
            }
            if attr.remaining() >= 2 {
                let b2 = attr.read_u8()?;
                let b3 = attr.read_u8()?;
                dynamic_range_type = b2 >> 4;
                color_space = b2 & 0x0F;
                cr_flag = (b3 & 0x80) != 0;
                hdr_plus_flag = (b3 & 0x40) != 0;
            }
        }
        0x03 | 0x04 | 0x80..=0x86 | 0xA1 | 0xA2 => {
            if attr.remaining() >= 4 {
                let b = attr.read_u8()?;
                format = b >> 4;
                rate = b & 0x0F;
                raw_lang.copy_from_slice(attr.read_bytes(3)?);
            }
        }
        0x90 | 0x91 => {
            if attr.remaining() >= 3 {
                raw_lang.copy_from_slice(attr.read_bytes(3)?);
            }
        }
        0x92 if attr.remaining() >= 4 => {
            char_code = attr.read_u8()?;
            raw_lang.copy_from_slice(attr.read_bytes(3)?);
        }
        _ => {}
    }

    Ok(StnStream {
        entry_type,
        pid,
        coding_type,
        format,
        rate,
        char_code,
        lang: normalize_lang(&raw_lang),
        raw_lang,
        dynamic_range_type,
        color_space,
        cr_flag,
        hdr_plus_flag,
    })
}

fn parse_sub_path(r: &mut Reader<'_>) -> Result<SubPath> {
    let len = r.read_u32()? as usize;
    let mut sub = r.subslice(r.pos(), len)?;
    r.skip(len)?;

    let _reserved0 = sub.read_u8()?;
    let subpath_type = sub.read_u8()?;
    let _reserved1 = sub.read_u8()?;
    let is_repeat = (sub.read_u8()? & 0x01) != 0;
    let _reserved2 = sub.read_u8()?;
    let num_items = sub.read_u8()? as usize;

    let mut items = Vec::with_capacity(num_items.min(256));
    for _ in 0..num_items {
        if sub.remaining() < 2 {
            break;
        }
        let item_len = sub.read_u16()? as usize;
        let mut isub = sub.subslice(sub.pos(), item_len)?;
        sub.skip(item_len)?;

        if isub.remaining() < 28 {
            continue;
        }
        let clip_id = isub.read_ascii(5)?;
        let codec_id = isub.read_ascii(4)?;
        let _flags = isub.read_u32()?;
        let stc_id = isub.read_u8()?;
        let in_time = isub.read_u32()?;
        let out_time = isub.read_u32()?;
        let sync_play_item_id = isub.read_u16()?;
        let sync_start_pts = isub.read_u32()?;
        items.push(SubPlayItem {
            clip_id,
            codec_id,
            stc_id,
            in_time,
            out_time,
            sync_play_item_id,
            sync_start_pts,
        });
    }

    Ok(SubPath {
        subpath_type,
        is_repeat,
        items,
    })
}

fn parse_marks_section(data: &[u8], offset: usize) -> Result<Vec<PlayListMark>> {
    let mut r = Reader::new(data);
    r.seek(offset)?;
    let len = r.read_u32()? as usize;
    let mut sub = r.subslice(r.pos(), len)?;

    if sub.remaining() < 2 {
        return Ok(Vec::new());
    }
    let count = sub.read_u16()? as usize;
    let mut marks = Vec::with_capacity(count.min(4096));
    for _ in 0..count {
        let _reserved = sub.read_u8()?;
        let mark_type = match sub.read_u8()? {
            1 => MarkType::Entry,
            2 => MarkType::Link,
            other => MarkType::Other(other),
        };
        let play_item_id = sub.read_u16()?;
        let time_stamp = sub.read_u32()?;
        let entry_es_pid = sub.read_u16()?;
        let duration = sub.read_u32()?;
        marks.push(PlayListMark {
            mark_type,
            play_item_id,
            time_stamp,
            entry_es_pid,
            duration,
        });
    }
    Ok(marks)
}
