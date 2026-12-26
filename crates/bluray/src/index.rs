//! Parser for `BDMV/index.bdmv` (versions 0100, 0200, and 0300 for UHD).

use crate::parse::Reader;
use mrr_core::{Error, Result};

/// Parsed `BDMV/index.bdmv`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexBdmv {
    /// Four-character version string (`"0100"`, `"0200"`, or `"0300"`).
    pub version: String,
    pub app_info: AppInfoBdmv,
    pub first_playback: Option<IndexEntry>,
    pub top_menu: Option<IndexEntry>,
    pub titles: Vec<IndexEntry>,
}

impl IndexBdmv {
    /// Version `0300` marks Ultra HD (4K) Blu-ray discs.
    pub fn is_uhd(&self) -> bool {
        self.version == "0300"
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AppInfoBdmv {
    pub initial_output_mode_3d: bool,
    pub content_exist_3d: bool,
    pub initial_dynamic_range_type: u8,
    pub video_format: u8,
    pub frame_rate: u8,
    pub user_data: [u8; 32],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectType {
    Hdmv,
    Bdj,
    Unknown(u8),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexEntry {
    pub object_type: ObjectType,
    pub access_type: u8,
    pub playback_type: u8,
    /// HDMV Movie Object ID (when `ObjectType::Hdmv`).
    pub id_ref: u16,
    /// BD-J object file name (when `ObjectType::Bdj`, 5 ASCII characters).
    pub bdj_name: String,
}

/// Parse a `BDMV/index.bdmv` file.
pub fn parse_index(data: &[u8]) -> Result<IndexBdmv> {
    let mut r = Reader::new(data);
    let magic = r.read_bytes(4)?;
    if magic != b"INDX" {
        return Err(Error::malformed("index.bdmv: missing INDX header"));
    }
    let version = r.read_ascii(4)?;
    if !matches!(version.as_str(), "0100" | "0200" | "0300") {
        return Err(Error::malformed(format!(
            "index.bdmv: unsupported version {version:?}"
        )));
    }

    let indexes_start = r.read_u32()? as usize;
    let _ext_start = r.read_u32()?;
    // Reserved 24 bytes complete the 40-byte header.
    r.skip(24)?;

    let app_info = if r.remaining() >= 4 {
        parse_app_info(&mut r)?
    } else {
        AppInfoBdmv::default()
    };

    let (first_playback, top_menu, titles) = if indexes_start != 0 {
        parse_indexes(data, indexes_start)?
    } else {
        (None, None, Vec::new())
    };

    Ok(IndexBdmv {
        version,
        app_info,
        first_playback,
        top_menu,
        titles,
    })
}

fn parse_app_info(r: &mut Reader<'_>) -> Result<AppInfoBdmv> {
    let len = r.read_u32()? as usize;
    if len == 0 {
        return Ok(AppInfoBdmv::default());
    }
    let mut sub = r.subslice(r.pos(), len)?;
    r.skip(len)?;

    let mut info = AppInfoBdmv::default();
    if sub.remaining() < 2 {
        return Ok(info);
    }
    let b0 = sub.read_u8()?;
    let b1 = sub.read_u8()?;
    info.initial_output_mode_3d = (b0 & 0x40) != 0;
    info.content_exist_3d = (b0 & 0x20) != 0;
    info.initial_dynamic_range_type = b0 & 0x0F;
    info.video_format = b1 >> 4;
    info.frame_rate = b1 & 0x0F;

    if sub.remaining() >= 32 {
        let user = sub.read_bytes(32)?;
        info.user_data.copy_from_slice(user);
    }
    Ok(info)
}

fn parse_indexes(
    data: &[u8],
    offset: usize,
) -> Result<(Option<IndexEntry>, Option<IndexEntry>, Vec<IndexEntry>)> {
    let mut r = Reader::new(data);
    r.seek(offset)?;
    let len = r.read_u32()? as usize;
    let mut sub = r.subslice(r.pos(), len)?;

    let first_playback = Some(parse_index_entry(&mut sub, false)?);
    let top_menu = Some(parse_index_entry(&mut sub, false)?);
    let num_titles = sub.read_u16()? as usize;
    let mut titles = Vec::with_capacity(num_titles.min(1024));
    for _ in 0..num_titles {
        titles.push(parse_index_entry(&mut sub, true)?);
    }
    Ok((first_playback, top_menu, titles))
}

fn parse_index_entry(r: &mut Reader<'_>, has_access_type: bool) -> Result<IndexEntry> {
    let raw = r.read_bytes(12)?;
    let obj_bits = raw[0] >> 6;
    let access_type = if has_access_type { (raw[0] >> 4) & 0x03 } else { 0 };
    let object_type = match obj_bits {
        1 => ObjectType::Hdmv,
        2 => ObjectType::Bdj,
        other => ObjectType::Unknown(other),
    };
    let playback_type = raw[4] >> 6;
    let (id_ref, bdj_name) = match object_type {
        ObjectType::Hdmv => (u16::from_be_bytes([raw[6], raw[7]]), String::new()),
        ObjectType::Bdj => {
            let name_bytes = &raw[6..11];
            let end = name_bytes.iter().position(|&c| c == 0).unwrap_or(5);
            (0, String::from_utf8_lossy(&name_bytes[..end]).into_owned())
        }
        ObjectType::Unknown(_) => (0, String::new()),
    };
    Ok(IndexEntry {
        object_type,
        access_type,
        playback_type,
        id_ref,
        bdj_name,
    })
}
