//! SCSI sense data decoder (both fixed 0x70/0x71 and descriptor 0x72/0x73 formats).

use std::fmt;

/// Standard SCSI sense keys.
pub const SK_NO_SENSE: u8 = 0x00;
pub const SK_RECOVERED_ERROR: u8 = 0x01;
pub const SK_NOT_READY: u8 = 0x02;
pub const SK_MEDIUM_ERROR: u8 = 0x03;
pub const SK_HARDWARE_ERROR: u8 = 0x04;
pub const SK_ILLEGAL_REQUEST: u8 = 0x05;
pub const SK_UNIT_ATTENTION: u8 = 0x06;
pub const SK_DATA_PROTECT: u8 = 0x07;
pub const SK_BLANK_CHECK: u8 = 0x08;
pub const SK_ABORTED_COMMAND: u8 = 0x0B;

/// Decoded SCSI sense record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SenseData {
    pub response_code: u8,
    pub deferred: bool,
    pub sense_key: u8,
    pub asc: u8,
    pub ascq: u8,
    /// Optional Information field (often the failing LBA on medium errors).
    pub info: Option<u64>,
    /// Optional Sense-Key-Specific progress indication (0..=65535).
    pub progress: Option<u16>,
}

impl SenseData {
    /// The unrecovered read error a drive should have reported for this sector.
    pub fn unreadable(lba: u64) -> Self {
        Self { response_code: 0x70, deferred: false, sense_key: SK_MEDIUM_ERROR, asc: 0x11, ascq: 0x05, info: Some(lba), progress: None }
    }

    /// Decode fixed-format (`0x70`/`0x71`) or descriptor-format (`0x72`/`0x73`) sense bytes.
    /// Returns `None` if `raw` is empty or does not start with a recognized response code.
    pub fn parse(raw: &[u8]) -> Option<Self> {
        let first = *raw.first()?;
        let response_code = first & 0x7F;
        match response_code {
            0x70 | 0x71 => Self::parse_fixed(raw, response_code),
            0x72 | 0x73 => Self::parse_descriptor(raw, response_code),
            _ => None,
        }
    }

    fn parse_fixed(raw: &[u8], response_code: u8) -> Option<Self> {
        if raw.len() < 3 {
            return None;
        }
        let valid = (raw[0] & 0x80) != 0;
        let sense_key = raw[2] & 0x0F;
        let info = if valid && raw.len() >= 7 {
            Some(u64::from(u32::from_be_bytes([raw[3], raw[4], raw[5], raw[6]])))
        } else {
            None
        };
        let add_len = raw.get(7).copied().unwrap_or(0) as usize;
        let avail = raw.len().min(8usize.saturating_add(add_len));
        let asc = if avail > 12 { raw[12] } else { 0 };
        let ascq = if avail > 13 { raw[13] } else { 0 };
        let progress = if avail >= 18 && (raw[15] & 0x80) != 0 && sense_key == SK_NOT_READY {
            Some(u16::from_be_bytes([raw[16], raw[17]]))
        } else {
            None
        };
        Some(Self {
            response_code,
            deferred: response_code == 0x71,
            sense_key,
            asc,
            ascq,
            info,
            progress,
        })
    }

    fn parse_descriptor(raw: &[u8], response_code: u8) -> Option<Self> {
        if raw.len() < 4 {
            return None;
        }
        let sense_key = raw[1] & 0x0F;
        let asc = raw[2];
        let ascq = raw[3];
        let add_len = raw.get(7).copied().unwrap_or(0) as usize;
        let limit = raw.len().min(8usize.saturating_add(add_len));

        let mut info = None;
        let mut progress = None;
        let mut pos = 8;
        while pos + 2 <= limit {
            let desc_type = raw[pos];
            let desc_len = raw[pos + 1] as usize;
            let body_start = pos + 2;
            let Some(body_end) = body_start.checked_add(desc_len) else {
                break;
            };
            if body_end > limit {
                break;
            }
            let body = &raw[body_start..body_end];
            match desc_type {
                // Information descriptor: byte 0 bit 7 = valid, bytes 2..10 = 64-bit BE info.
                0x00 if body.len() >= 10 && (body[0] & 0x80) != 0 => {
                    let bytes: [u8; 8] = body[2..10].try_into().ok()?;
                    info = Some(u64::from_be_bytes(bytes));
                }
                // Sense Key Specific descriptor.
                0x02 if body.len() >= 6 && (body[2] & 0x80) != 0 && sense_key == SK_NOT_READY => {
                    progress = Some(u16::from_be_bytes([body[3], body[4]]));
                }
                _ => {}
            }
            pos = body_end;
        }

        Some(Self {
            response_code,
            deferred: response_code == 0x73,
            sense_key,
            asc,
            ascq,
            info,
            progress,
        })
    }

    pub fn is_recovered(&self) -> bool {
        self.sense_key == SK_RECOVERED_ERROR || self.sense_key == SK_NO_SENSE
    }

    pub fn is_unit_attention(&self) -> bool {
        self.sense_key == SK_UNIT_ATTENTION
    }

    pub fn is_media_changed(&self) -> bool {
        self.sense_key == SK_UNIT_ATTENTION && self.asc == 0x28
    }

    pub fn is_becoming_ready(&self) -> bool {
        self.sense_key == SK_NOT_READY
            && self.asc == 0x04
            && matches!(self.ascq, 0x01 | 0x04 | 0x07 | 0x08)
    }

    pub fn is_no_medium(&self) -> bool {
        self.sense_key == SK_NOT_READY && self.asc == 0x3A
    }

    pub fn is_tray_open(&self) -> bool {
        self.sense_key == SK_NOT_READY && self.asc == 0x3A && self.ascq == 0x02
    }

    /// Drive reports incompatible or unrecognized media (ASC `0x30`: e.g. 30/00 incompatible medium
    /// installed, 30/01 unknown format, 30/02 incompatible format).
    pub fn is_incompatible_medium(&self) -> bool {
        self.sense_key == SK_NOT_READY && self.asc == 0x30
    }

    pub fn is_copy_protection_error(&self) -> bool {
        self.sense_key == SK_ILLEGAL_REQUEST && self.asc == 0x6F
    }

    pub fn is_scrambled_without_auth(&self) -> bool {
        self.sense_key == SK_ILLEGAL_REQUEST && self.asc == 0x6F && self.ascq == 0x03
    }

    pub fn is_illegal_request(&self) -> bool {
        self.sense_key == SK_ILLEGAL_REQUEST
    }

    pub fn is_medium_or_read_error(&self) -> bool {
        matches!(self.sense_key, SK_MEDIUM_ERROR | SK_HARDWARE_ERROR | SK_ABORTED_COMMAND)
            || (self.sense_key == SK_ILLEGAL_REQUEST && matches!(self.asc, 0x63 | 0x64))
    }

    pub fn key_name(&self) -> &'static str {
        sense_key_name(self.sense_key)
    }

    pub fn asc_description(&self) -> &'static str {
        asc_ascq_description(self.asc, self.ascq)
    }
}

impl fmt::Display for SenseData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} (SK={:02X} ASC={:02X} ASCQ={:02X}: {})",
            self.key_name(),
            self.sense_key,
            self.asc,
            self.ascq,
            self.asc_description()
        )?;
        if let Some(info) = self.info {
            write!(f, " [info={info}]")?;
        }
        Ok(())
    }
}

pub fn sense_key_name(sk: u8) -> &'static str {
    match sk {
        0x00 => "NO SENSE",
        0x01 => "RECOVERED ERROR",
        0x02 => "NOT READY",
        0x03 => "MEDIUM ERROR",
        0x04 => "HARDWARE ERROR",
        0x05 => "ILLEGAL REQUEST",
        0x06 => "UNIT ATTENTION",
        0x07 => "DATA PROTECT",
        0x08 => "BLANK CHECK",
        0x09 => "VENDOR SPECIFIC",
        0x0A => "COPY ABORTED",
        0x0B => "ABORTED COMMAND",
        0x0D => "VOLUME OVERFLOW",
        0x0E => "MISCOMPARE",
        _ => "UNKNOWN SENSE KEY",
    }
}

pub fn asc_ascq_description(asc: u8, ascq: u8) -> &'static str {
    match (asc, ascq) {
        (0x00, 0x00) => "no additional sense information",
        (0x02, 0x00) => "no seek complete",
        (0x04, 0x00) => "logical unit not ready, cause not reportable",
        (0x04, 0x01) => "logical unit is in process of becoming ready",
        (0x04, 0x02) => "logical unit not ready, initializing command required",
        (0x04, 0x04) => "logical unit not ready, format in progress",
        (0x04, 0x07) => "logical unit not ready, operation in progress",
        (0x04, 0x08) => "logical unit not ready, long write in progress",
        (0x06, 0x00) => "no reference position found",
        (0x08, 0x00) => "logical unit communication failure",
        (0x08, 0x01) => "logical unit communication time-out",
        (0x11, 0x00) => "unrecovered read error",
        (0x11, 0x01) => "read retries exhausted",
        (0x11, 0x02) => "error too long to correct",
        (0x11, 0x05) => "L-EC uncorrectable error",
        (0x11, 0x06) => "CIRC unrecovered error",
        (0x15, 0x00) => "random positioning error",
        (0x15, 0x01) => "mechanical positioning error",
        (0x15, 0x02) => "positioning error detected by read of medium",
        (0x20, 0x00) => "invalid command operation code",
        (0x21, 0x00) => "logical block address out of range",
        (0x24, 0x00) => "invalid field in CDB",
        (0x26, 0x00) => "invalid field in parameter list",
        (0x28, 0x00) => "not ready to ready change, medium may have changed",
        (0x29, 0x00) => "power on, reset, or bus device reset occurred",
        (0x2A, 0x01) => "mode parameters changed",
        (0x2C, 0x00) => "command sequence error",
        (0x30, 0x00) => "incompatible medium installed",
        (0x30, 0x01) => "cannot read medium - unknown format",
        (0x30, 0x02) => "cannot read medium - incompatible format",
        (0x3A, 0x00) => "medium not present",
        (0x3A, 0x01) => "medium not present - tray closed",
        (0x3A, 0x02) => "medium not present - tray open",
        (0x3A, 0x03) => "medium not present - loadable",
        (0x3B, 0x16) => "mechanical positioning or changer error",
        (0x53, 0x00) => "media load or eject failed",
        (0x53, 0x02) => "medium removal prevented",
        (0x5A, 0x01) => "operator medium removal request",
        (0x63, 0x00) => "end of user area encountered on this track",
        (0x64, 0x00) => "illegal mode for this track",
        (0x6F, 0x00) => "copy protection key exchange failure - authentication failure",
        (0x6F, 0x01) => "copy protection key exchange failure - key not present",
        (0x6F, 0x02) => "copy protection key exchange failure - key not established",
        (0x6F, 0x03) => "read of scrambled sector without authentication",
        (0x6F, 0x04) => "media region code is mismatched to logical unit region",
        (0x6F, 0x05) => "drive region must be permanent/region reset count error",
        _ => "unrecognized sense detail",
    }
}
