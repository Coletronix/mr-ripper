//! Bounds-checked parsers for MMC/SCSI response payloads.

use crate::scsi::cdb::{
    FEATURE_AACS, FEATURE_BD_READ, FEATURE_CD_READ, FEATURE_DVD_CSS, FEATURE_DVD_READ,
    FEATURE_PROFILE_LIST,
};
use crate::types::MediaProfile;
use mrr_core::{C2_BYTES, CD_SECTOR, Error, Result, Toc, TocEntry};

/// Parsed fields of a standard 36-byte `INQUIRY` response.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InquiryInfo {
    pub peripheral_device_type: u8,
    pub removable: bool,
    pub vendor: String,
    pub model: String,
    pub firmware: String,
}

pub fn parse_inquiry(data: &[u8]) -> Result<InquiryInfo> {
    if data.len() < 36 {
        return Err(Error::malformed(format!(
            "INQUIRY response too short ({} bytes, need 36)",
            data.len()
        )));
    }
    Ok(InquiryInfo {
        peripheral_device_type: data[0] & 0x1F,
        removable: (data[1] & 0x80) != 0,
        vendor: ascii_trimmed(&data[8..16]),
        model: ascii_trimmed(&data[16..32]),
        firmware: ascii_trimmed(&data[32..36]),
    })
}

/// Capabilities and current profile decoded from `GET CONFIGURATION`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConfigurationInfo {
    pub current_profile: MediaProfile,
    pub supported_profiles: Vec<MediaProfile>,
    pub reads_cd: bool,
    pub reads_dvd: bool,
    pub reads_bd: bool,
    pub supports_c2: Option<bool>,
    pub supports_cd_text: bool,
    pub supports_css: bool,
    pub css_current: bool,
    pub supports_aacs: bool,
    pub aacs_current: bool,
}

pub fn parse_get_configuration(data: &[u8]) -> Result<ConfigurationInfo> {
    if data.len() < 8 {
        return Err(Error::malformed(format!(
            "GET CONFIGURATION header too short ({} bytes)",
            data.len()
        )));
    }
    let data_len = u32::from_be_bytes([data[0], data[1], data[2], data[3]]) as usize;
    let limit = data.len().min(4usize.saturating_add(data_len));
    let current_profile = MediaProfile::from_code(u16::from_be_bytes([data[6], data[7]]));

    let mut info = ConfigurationInfo { current_profile, ..Default::default() };

    let mut pos = 8;
    while pos + 4 <= limit {
        let feature = u16::from_be_bytes([data[pos], data[pos + 1]]);
        let flags = data[pos + 2];
        let current = (flags & 0x01) != 0;
        let add_len = data[pos + 3] as usize;
        let body_start = pos + 4;
        let Some(body_end) = body_start.checked_add(add_len) else {
            break;
        };
        if body_end > limit {
            break;
        }
        let body = &data[body_start..body_end];

        match feature {
            FEATURE_PROFILE_LIST => {
                for chunk in body.as_chunks::<4>().0 {
                    let profile = MediaProfile::from_code(u16::from_be_bytes([chunk[0], chunk[1]]));
                    if profile.is_cd() {
                        info.reads_cd = true;
                    } else if profile.is_dvd() {
                        info.reads_dvd = true;
                    } else if profile.is_bd() {
                        info.reads_bd = true;
                    }
                    info.supported_profiles.push(profile);
                }
            }
            FEATURE_CD_READ => {
                info.reads_cd = true;
                if let Some(&byte0) = body.first() {
                    info.supports_cd_text = (byte0 & 0x01) != 0;
                    info.supports_c2 = Some((byte0 & 0x02) != 0);
                }
            }
            FEATURE_DVD_READ => {
                info.reads_dvd = true;
            }
            FEATURE_BD_READ => {
                info.reads_bd = true;
            }
            FEATURE_DVD_CSS => {
                info.supports_css = true;
                info.css_current = current;
            }
            FEATURE_AACS => {
                info.supports_aacs = true;
                info.aacs_current = current;
            }
            _ => {}
        }

        pos = body_end;
    }

    Ok(info)
}

/// Capabilities extracted from `MODE SENSE(10)` page `0x2A` (MM Capabilities & Mechanical Status).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModePage2aCaps {
    pub reads_cd: bool,
    pub reads_dvd: bool,
    pub supports_c2: bool,
}

pub fn parse_mode_sense_2a(data: &[u8]) -> Result<ModePage2aCaps> {
    if data.len() < 8 {
        return Err(Error::malformed("MODE SENSE(10) header too short"));
    }
    let block_desc_len = u16::from_be_bytes([data[6], data[7]]) as usize;
    let page_start = 8usize.saturating_add(block_desc_len);
    if page_start + 6 > data.len() {
        return Err(Error::malformed("MODE SENSE(10) page 0x2A truncated"));
    }
    let page = &data[page_start..];
    if page[0] & 0x3F != 0x2A {
        return Err(Error::malformed(format!(
            "unexpected mode page 0x{:02X}, expected 0x2A",
            page[0] & 0x3F
        )));
    }
    Ok(ModePage2aCaps {
        reads_cd: true,
        reads_dvd: (page[2] & 0x08) != 0,
        supports_c2: (page[5] & 0x10) != 0,
    })
}

/// Decoded Media Status event from `GET EVENT STATUS NOTIFICATION` (class 4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MediaEventStatus {
    pub event_code: u8,
    pub door_open: bool,
    pub media_present: bool,
}

pub fn parse_event_status_media(data: &[u8]) -> Result<Option<MediaEventStatus>> {
    if data.len() < 4 {
        return Err(Error::malformed("GET EVENT STATUS NOTIFICATION header too short"));
    }
    let event_data_len = u16::from_be_bytes([data[0], data[1]]) as usize;
    let nea = (data[2] & 0x80) != 0;
    let class = data[2] & 0x07;
    if nea || class != 4 || event_data_len < 4 || data.len() < 8 {
        return Ok(None);
    }
    Ok(Some(MediaEventStatus {
        event_code: data[4] & 0x0F,
        door_open: (data[5] & 0x01) != 0,
        media_present: (data[5] & 0x02) != 0,
    }))
}

/// Parse `READ CAPACITY(10)` response: `(last_lba, block_len)`.
pub fn parse_read_capacity_10(data: &[u8]) -> Result<(u32, u32)> {
    if data.len() < 8 {
        return Err(Error::malformed("READ CAPACITY(10) response too short"));
    }
    let last_lba = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
    let block_len = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
    Ok((last_lba, block_len))
}

/// Parse `READ CAPACITY(16)` response: `(last_lba, block_len)`.
pub fn parse_read_capacity_16(data: &[u8]) -> Result<(u64, u32)> {
    if data.len() < 12 {
        return Err(Error::malformed("READ CAPACITY(16) response too short"));
    }
    let last_lba = u64::from_be_bytes([
        data[0], data[1], data[2], data[3], data[4], data[5], data[6], data[7],
    ]);
    let block_len = u32::from_be_bytes([data[8], data[9], data[10], data[11]]);
    Ok((last_lba, block_len))
}

/// Convert CD MSF address (`00:02:00` = LBA 0) to zero-based LBA.
pub fn msf_to_lba(min: u8, sec: u8, frame: u8) -> Result<u32> {
    if sec >= 60 || frame >= 75 {
        return Err(Error::malformed(format!("invalid CD MSF {min:02}:{sec:02}:{frame:02}")));
    }
    let frames = u32::from(min) * 60 * 75 + u32::from(sec) * 75 + u32::from(frame);
    frames
        .checked_sub(150)
        .ok_or_else(|| Error::malformed(format!("CD MSF before 00:02:00: {min:02}:{sec:02}:{frame:02}")))
}

/// Parse `READ TOC` format 0 (Formatted TOC, LBA addressing).
pub fn parse_toc_format0(data: &[u8]) -> Result<Toc> {
    if data.len() < 4 {
        return Err(Error::malformed("READ TOC format 0 header too short"));
    }
    let data_len = u16::from_be_bytes([data[0], data[1]]) as usize;
    let limit = data.len().min(2usize.saturating_add(data_len));
    if limit < 4 {
        return Err(Error::malformed("READ TOC format 0 has empty payload"));
    }

    let mut entries = Vec::new();
    let mut leadout = None;

    for desc in data[4..limit].as_chunks::<8>().0 {
        let control = desc[1] & 0x0F;
        let track_no = desc[2];
        let lba = u32::from_be_bytes([desc[4], desc[5], desc[6], desc[7]]);
        if track_no == 0xAA {
            leadout = Some(lba);
        } else if (1..=99).contains(&track_no) {
            entries.push(TocEntry { number: track_no, control, lba });
        }
    }

    entries.sort_by_key(|e| e.number);
    entries.dedup_by_key(|e| e.number);

    let Some(leadout) = leadout else {
        return Err(Error::malformed("READ TOC format 0 missing lead-out (0xAA)"));
    };
    if entries.is_empty() {
        return Err(Error::malformed("READ TOC format 0 contains no tracks"));
    }

    Ok(Toc { entries, leadout, first_session_leadout: None })
}

/// Parse `READ TOC` format 2 (Full TOC across all sessions, MSF addressing).
pub fn parse_toc_format2(data: &[u8]) -> Result<Toc> {
    if data.len() < 4 {
        return Err(Error::malformed("READ TOC format 2 header too short"));
    }
    let data_len = u16::from_be_bytes([data[0], data[1]]) as usize;
    let limit = data.len().min(2usize.saturating_add(data_len));
    if limit < 4 {
        return Err(Error::malformed("READ TOC format 2 has empty payload"));
    }

    let mut entries = Vec::new();
    let mut session_leadouts: Vec<(u8, u32)> = Vec::new();

    for desc in data[4..limit].as_chunks::<11>().0 {
        let session = desc[0];
        let adr = (desc[1] >> 4) & 0x0F;
        let control = desc[1] & 0x0F;
        let point = desc[3];

        // Only ADR=1 carries standard track and A0/A1/A2 lead-in pointers.
        if adr != 1 {
            continue;
        }

        let (pmin, psec, pframe) = (desc[8], desc[9], desc[10]);
        match point {
            1..=99 => {
                let lba = msf_to_lba(pmin, psec, pframe)?;
                entries.push(TocEntry { number: point, control, lba });
            }
            0xA2 => {
                let lba = msf_to_lba(pmin, psec, pframe)?;
                if let Some(existing) = session_leadouts.iter_mut().find(|(s, _)| *s == session) {
                    existing.1 = lba;
                } else {
                    session_leadouts.push((session, lba));
                }
            }
            _ => {}
        }
    }

    entries.sort_by_key(|e| e.number);
    entries.dedup_by_key(|e| e.number);
    session_leadouts.sort_by_key(|(s, _)| *s);

    if entries.is_empty() {
        return Err(Error::malformed("READ TOC format 2 contains no tracks"));
    }
    let Some(&(_, leadout)) = session_leadouts.last() else {
        return Err(Error::malformed("READ TOC format 2 missing lead-out (0xA2)"));
    };
    let first_session_leadout =
        if session_leadouts.len() > 1 { Some(session_leadouts[0].1) } else { None };

    Ok(Toc { entries, leadout, first_session_leadout })
}

/// Parse `READ TOC` format 5 (CD-Text), returning raw 18-byte pack bytes without the 4-byte header.
pub fn parse_toc_format5(data: &[u8]) -> Result<Option<Vec<u8>>> {
    if data.len() < 4 {
        return Err(Error::malformed("READ TOC format 5 header too short"));
    }
    let data_len = u16::from_be_bytes([data[0], data[1]]) as usize;
    let limit = data.len().min(2usize.saturating_add(data_len));
    if limit <= 4 {
        return Ok(None);
    }
    let payload = &data[4..limit];
    if payload.len() < 18 {
        return Ok(None);
    }
    Ok(Some(payload.to_vec()))
}

/// Parse `READ SUB-CHANNEL` format `0x02` (Media Catalog Number / barcode).
pub fn parse_subchannel_mcn(data: &[u8]) -> Result<Option<String>> {
    if data.len() < 24 {
        return Err(Error::malformed("READ SUB-CHANNEL MCN response too short"));
    }
    if (data[8] & 0x80) == 0 {
        return Ok(None);
    }
    Ok(clean_subchannel_code(&data[9..22]))
}

/// Parse `READ SUB-CHANNEL` format `0x03` (Track ISRC).
pub fn parse_subchannel_isrc(data: &[u8]) -> Result<Option<String>> {
    if data.len() < 24 {
        return Err(Error::malformed("READ SUB-CHANNEL ISRC response too short"));
    }
    if (data[8] & 0x80) == 0 {
        return Ok(None);
    }
    Ok(clean_subchannel_code(&data[9..21]))
}

/// Clean an ASCII MCN or ISRC byte slice (stop at NUL, trim whitespace, drop all-zero placeholders).
pub fn clean_subchannel_code(raw: &[u8]) -> Option<String> {
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    let s = std::str::from_utf8(&raw[..end]).ok()?.trim();
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_alphanumeric()) || s.bytes().all(|b| b == b'0')
    {
        None
    } else {
        Some(s.to_owned())
    }
}

/// Parsed DVD Copyright Information (`READ DISC STRUCTURE` media type 0, format `0x01`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DvdCopyrightInfo {
    /// Copyright Protection System Type (`0x00` = None, `0x01` = CSS/CPPM, `0x02` = CPRM, `0x03` = AACS).
    pub protection_type: u8,
    /// Region Management Information bitmask (bit cleared = region allowed).
    pub region_mask: u8,
}

impl DvdCopyrightInfo {
    pub fn has_css(self) -> bool {
        self.protection_type == 0x01
    }
}

pub fn parse_dvd_copyright(data: &[u8]) -> Result<DvdCopyrightInfo> {
    if data.len() < 6 {
        return Err(Error::malformed("READ DISC STRUCTURE DVD copyright response too short"));
    }
    Ok(DvdCopyrightInfo { protection_type: data[4], region_mask: data[5] })
}

/// Check whether a `READ DISC STRUCTURE` format `0x83` (AACS MKB) response indicates AACS is present.
pub fn parse_bd_aacs_mkb_present(data: &[u8]) -> Result<bool> {
    if data.len() < 4 {
        return Err(Error::malformed("READ DISC STRUCTURE AACS MKB header too short"));
    }
    let struct_len = u16::from_be_bytes([data[0], data[1]]) as usize;
    let limit = data.len().min(2usize.saturating_add(struct_len));
    if limit <= 4 {
        return Ok(false);
    }
    let payload = &data[4..limit];
    // An AACS Media Key Block begins with typed records (e.g. 0x10 Type & Version) and is non-zero.
    Ok(payload.len() >= 4 && payload.iter().any(|&b| b != 0))
}

/// De-interleave `READ CD` output (`[2352 PCM | 294 C2]` per sector) into separate PCM and C2 vectors.
pub fn deinterleave_cdda_c2(raw: &[u8], sector_count: usize) -> Result<(Vec<u8>, Vec<u8>)> {
    let stride = CD_SECTOR + C2_BYTES;
    let expected = sector_count
        .checked_mul(stride)
        .ok_or_else(|| Error::malformed("CD-DA + C2 buffer length overflow"))?;
    if raw.len() < expected {
        return Err(Error::malformed(format!(
            "short CD-DA + C2 transfer: got {} bytes, expected {}",
            raw.len(),
            expected
        )));
    }
    let mut pcm = Vec::with_capacity(sector_count * CD_SECTOR);
    let mut c2 = Vec::with_capacity(sector_count * C2_BYTES);
    for chunk in raw[..expected].chunks_exact(stride) {
        pcm.extend_from_slice(&chunk[..CD_SECTOR]);
        c2.extend_from_slice(&chunk[CD_SECTOR..]);
    }
    Ok((pcm, c2))
}

fn ascii_trimmed(bytes: &[u8]) -> String {
    let s: String = bytes
        .iter()
        .map(|&b| if (0x20..=0x7E).contains(&b) { b as char } else { ' ' })
        .collect();
    s.trim().to_owned()
}
