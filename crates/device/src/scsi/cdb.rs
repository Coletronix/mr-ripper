//! SCSI / MMC Command Descriptor Block (CDB) builders.
//!
//! Only read, query, and tray/speed control commands are constructed here; write, format, and
//! firmware update opcodes are intentionally absent.

/// SCSI status bytes.
pub const STATUS_GOOD: u8 = 0x00;
pub const STATUS_CHECK_CONDITION: u8 = 0x02;
pub const STATUS_BUSY: u8 = 0x08;
pub const STATUS_TASK_SET_FULL: u8 = 0x28;

/// MMC `GET CONFIGURATION` Request Type values.
pub const GET_CONFIG_RT_ALL: u8 = 0x00;
pub const GET_CONFIG_RT_CURRENT: u8 = 0x01;
pub const GET_CONFIG_RT_ONE: u8 = 0x02;

/// MMC `GET CONFIGURATION` feature codes we inspect.
pub const FEATURE_PROFILE_LIST: u16 = 0x0000;
pub const FEATURE_CD_READ: u16 = 0x001E;
pub const FEATURE_DVD_READ: u16 = 0x001F;
pub const FEATURE_BD_READ: u16 = 0x0040;
pub const FEATURE_DVD_CSS: u16 = 0x0106;
pub const FEATURE_AACS: u16 = 0x010D;

/// MMC `GET EVENT STATUS NOTIFICATION` notification class mask for Media Status (bit 4).
pub const EVENT_CLASS_MEDIA_MASK: u8 = 0x10;

/// MMC `READ TOC/PMA/ATIP` format codes.
pub const TOC_FORMAT_FORMATTED: u8 = 0x00;
pub const TOC_FORMAT_FULL: u8 = 0x02;
pub const TOC_FORMAT_CD_TEXT: u8 = 0x05;

/// MMC `READ SUB-CHANNEL` data format codes.
pub const SUBCHANNEL_FORMAT_MCN: u8 = 0x02;
pub const SUBCHANNEL_FORMAT_ISRC: u8 = 0x03;

/// MMC `READ DISC STRUCTURE` media types and format codes.
pub const DISC_STRUCT_MEDIA_DVD: u8 = 0x00;
pub const DISC_STRUCT_MEDIA_BD: u8 = 0x01;
pub const DISC_STRUCT_FORMAT_DVD_COPYRIGHT: u8 = 0x01;
pub const DISC_STRUCT_FORMAT_AACS_MKB: u8 = 0x83;
pub const DISC_STRUCT_FORMAT_LIST: u8 = 0xFF;

/// `TEST UNIT READY` (0x00).
pub fn test_unit_ready() -> [u8; 6] {
    [0x00, 0, 0, 0, 0, 0]
}

/// `REQUEST SENSE` (0x03).
pub fn request_sense(alloc_len: u8) -> [u8; 6] {
    [0x03, 0, 0, 0, alloc_len, 0]
}

/// `INQUIRY` (0x12).
pub fn inquiry(alloc_len: u16) -> [u8; 6] {
    let [hi, lo] = alloc_len.to_be_bytes();
    [0x12, 0x00, 0x00, hi, lo, 0x00]
}

/// `START STOP UNIT` (0x1B).
///
/// - Eject tray: `load_eject = true, start = false` (`0x02`)
/// - Close tray / load: `load_eject = true, start = true` (`0x03`)
pub fn start_stop_unit(load_eject: bool, start: bool) -> [u8; 6] {
    let flags = (u8::from(load_eject) << 1) | u8::from(start);
    [0x1B, 0x00, 0x00, 0x00, flags, 0x00]
}

/// `PREVENT ALLOW MEDIUM REMOVAL` (0x1E).
pub fn prevent_allow_medium_removal(prevent: bool) -> [u8; 6] {
    [0x1E, 0x00, 0x00, 0x00, u8::from(prevent), 0x00]
}

/// `READ CAPACITY(10)` (0x25).
pub fn read_capacity_10() -> [u8; 10] {
    [0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0]
}

/// `READ CAPACITY(16)` via `SERVICE ACTION IN(16)` (0x9E / 0x10).
pub fn read_capacity_16(alloc_len: u32) -> [u8; 16] {
    let [b0, b1, b2, b3] = alloc_len.to_be_bytes();
    [0x9E, 0x10, 0, 0, 0, 0, 0, 0, 0, 0, b0, b1, b2, b3, 0, 0]
}

/// `READ(10)` (0x28).
pub fn read_10(lba: u32, blocks: u16) -> [u8; 10] {
    let [l0, l1, l2, l3] = lba.to_be_bytes();
    let [c0, c1] = blocks.to_be_bytes();
    [0x28, 0x00, l0, l1, l2, l3, 0x00, c0, c1, 0x00]
}

/// `READ(12)` (0xA8).
pub fn read_12(lba: u32, blocks: u32) -> [u8; 12] {
    let [l0, l1, l2, l3] = lba.to_be_bytes();
    let [c0, c1, c2, c3] = blocks.to_be_bytes();
    [0xA8, 0x00, l0, l1, l2, l3, c0, c1, c2, c3, 0x00, 0x00]
}

/// `READ SUB-CHANNEL` (0x42) with SubQ enabled.
pub fn read_sub_channel(format: u8, track: u8, alloc_len: u16) -> [u8; 10] {
    let [hi, lo] = alloc_len.to_be_bytes();
    [0x42, 0x00, 0x40, format, 0x00, 0x00, track, hi, lo, 0x00]
}

/// `READ TOC/PMA/ATIP` (0x43).
pub fn read_toc(format: u8, msf: bool, track_or_session: u8, alloc_len: u16) -> [u8; 10] {
    let [hi, lo] = alloc_len.to_be_bytes();
    let msf_flag = if msf { 0x02 } else { 0x00 };
    [0x43, msf_flag, format & 0x0F, 0x00, 0x00, 0x00, track_or_session, hi, lo, 0x00]
}

/// `GET CONFIGURATION` (0x46).
pub fn get_configuration(rt: u8, starting_feature: u16, alloc_len: u16) -> [u8; 10] {
    let [f0, f1] = starting_feature.to_be_bytes();
    let [a0, a1] = alloc_len.to_be_bytes();
    [0x46, rt & 0x03, f0, f1, 0x00, 0x00, 0x00, a0, a1, 0x00]
}

/// `GET EVENT STATUS NOTIFICATION` (0x4A), polled mode.
pub fn get_event_status_notification(class_request: u8, alloc_len: u16) -> [u8; 10] {
    let [a0, a1] = alloc_len.to_be_bytes();
    [0x4A, 0x01, 0x00, 0x00, class_request, 0x00, 0x00, a0, a1, 0x00]
}

/// `MODE SENSE(10)` (0x5A) with DBD (disable block descriptors) set.
pub fn mode_sense_10(page_code: u8, alloc_len: u16) -> [u8; 10] {
    let [a0, a1] = alloc_len.to_be_bytes();
    [0x5A, 0x08, page_code & 0x3F, 0x00, 0x00, 0x00, 0x00, a0, a1, 0x00]
}

/// `READ DISC STRUCTURE` (0xAD).
pub fn read_disc_structure(
    media_type: u8,
    address: u32,
    layer: u8,
    format: u8,
    alloc_len: u16,
) -> [u8; 12] {
    let [a0, a1, a2, a3] = address.to_be_bytes();
    let [l0, l1] = alloc_len.to_be_bytes();
    [0xAD, media_type & 0x0F, a0, a1, a2, a3, layer, format, l0, l1, 0x00, 0x00]
}

/// `SET STREAMING` (0xB6) CDB; pairs with [`set_streaming_descriptor`].
pub fn set_streaming(param_list_len: u16) -> [u8; 12] {
    let [hi, lo] = param_list_len.to_be_bytes();
    [0xB6, 0, 0, 0, 0, 0, 0, 0, 0, hi, lo, 0]
}

/// 28-byte MMC Performance Descriptor for `SET STREAMING`.
///
/// Passing `None` sets the Restore Drive Defaults (RDD) bit so the drive reverts to full speed.
pub fn set_streaming_descriptor(kbps: Option<u32>, end_lba: u32) -> [u8; 28] {
    let mut desc = [0u8; 28];
    match kbps {
        None => {
            // Bit 2 = RDD (Restore Drive Defaults).
            desc[0] = 0x04;
        }
        Some(rate) => {
            let rate = rate.max(1);
            desc[8..12].copy_from_slice(&end_lba.to_be_bytes());
            // Read Size in kB per Read Time (1000 ms).
            desc[12..16].copy_from_slice(&rate.to_be_bytes());
            desc[16..20].copy_from_slice(&1000u32.to_be_bytes());
            // Populate write timing fields to a valid non-zero pair even though we never write,
            // as some drives reject zero write time in SET STREAMING descriptors.
            desc[20..24].copy_from_slice(&rate.to_be_bytes());
            desc[24..28].copy_from_slice(&1000u32.to_be_bytes());
        }
    }
    desc
}

/// `SET CD SPEED` (0xBB). `read_kbps = 0xFFFF` selects the drive's maximum speed.
pub fn set_cd_speed(read_kbps: u16) -> [u8; 12] {
    let [hi, lo] = read_kbps.to_be_bytes();
    [0xBB, 0x00, hi, lo, 0xFF, 0xFF, 0, 0, 0, 0, 0, 0]
}

/// `READ CD` (0xBE) for CD-DA audio sectors, optionally including 294-byte C2 error flag blocks.
///
/// `lba` is encoded as big-endian two's complement `i32` so negative lead-in LBAs work.
/// `blocks` is truncated to 24 bits (callers chunk to the transport limit).
pub fn read_cd_audio(lba: i32, blocks: u32, with_c2: bool) -> [u8; 12] {
    let [l0, l1, l2, l3] = lba.to_be_bytes();
    let b0 = ((blocks >> 16) & 0xFF) as u8;
    let b1 = ((blocks >> 8) & 0xFF) as u8;
    let b2 = (blocks & 0xFF) as u8;
    // Byte 1: Expected Sector Type = 001b (CD-DA) << 2 = 0x04.
    // Byte 9: 0xF8 = Sync + All Headers + User Data + EDC/ECC (2352 bytes for CD-DA).
    //         Bit 1 (0x02) = Error Flags 01b -> 294-byte C2 error flag block per sector.
    let flags = if with_c2 { 0xFA } else { 0xF8 };
    [0xBE, 0x04, l0, l1, l2, l3, b0, b1, b2, flags, 0x00, 0x00]
}

/// `READ CD` of whole 2352-byte sectors of any type: sync, headers, user data and EDC/ECC.
pub fn read_cd_raw(lba: u32, blocks: u32) -> [u8; 12] {
    let [l0, l1, l2, l3] = lba.to_be_bytes();
    let [_, b0, b1, b2] = blocks.to_be_bytes();
    [0xBE, 0x00, l0, l1, l2, l3, b0, b1, b2, 0xF8, 0x00, 0x00]
}
