//! MPEG-2 Program Stream pack parsing, NAV pack inspection, CSS check and 33-bit clock rewriting.

use crate::css::css_install_hint;
use mrr_core::{Error, Result, SECTOR};

/// Bitmask for 33-bit 90 kHz MPEG timestamps (`2^33 - 1`).
pub const MASK_33: u64 = (1u64 << 33) - 1;

/// Add two 33-bit timestamps modulo `2^33`.
#[inline]
pub fn add_33(a: u64, b: u64) -> u64 {
    a.wrapping_add(b) & MASK_33
}

/// Subtract two 33-bit timestamps modulo `2^33` (`a - b mod 2^33`).
#[inline]
pub fn sub_33(a: u64, b: u64) -> u64 {
    a.wrapping_sub(b) & MASK_33
}

/// Signed shortest distance `a - b` on the 33-bit clock ring (`[-2^32, 2^32 - 1]`).
#[inline]
pub fn signed_diff_33(a: u64, b: u64) -> i64 {
    let d = sub_33(a, b);
    if d >= (1u64 << 32) {
        (d as i64) - (1i64 << 33)
    } else {
        d as i64
    }
}

/// Extracted PCI + DSI fields from a DVD-Video NAV pack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NavPack {
    /// Pack SCR base (90 kHz).
    pub scr_base: u64,
    /// PCI `vobu_s_ptm`: start presentation time of this VOBU (90 kHz).
    pub vobu_s_ptm: u32,
    /// PCI `vobu_e_ptm`: end presentation time of this VOBU (90 kHz).
    pub vobu_e_ptm: u32,
    /// PCI `vobu_se_e_ptm`: sequence end presentation time, if non-zero.
    pub vobu_se_e_ptm: u32,
    /// DSI `nv_pck_lbn`: VTS-relative sector address of this NAV pack.
    pub nv_pck_lbn: u32,
    /// DSI `vobu_ea`: offset in sectors from this NAV pack to the last sector of the VOBU.
    pub vobu_ea: u32,
    pub vob_id: u16,
    pub cell_id: u8,
    /// DSI `sml_pbi.category` flags (bit 14 = ILVU, bit 13 = unit start, bit 12 = unit end).
    pub sml_category: u16,
    /// DSI `sml_pbi.ilvu_ea`: offset in sectors to the last sector of this ILVU.
    pub ilvu_ea: u32,
    /// DSI `sml_pbi.ilvu_sa`: offset in sectors to the first sector of the next ILVU for this angle.
    pub ilvu_sa: u32,
    /// DSI `sml_pbi.size`: sector count of the next ILVU.
    pub next_ilvu_size: u16,
}

impl NavPack {
    pub fn is_ilvu(&self) -> bool {
        (self.sml_category & 0x4000) != 0
    }

    pub fn is_ilvu_end(&self) -> bool {
        (self.sml_category & 0x1000) != 0
    }
}

/// Subpicture PES packet found inside a rewritten pack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubpicturePacket {
    /// Substream ID (`0x20..=0x3F`).
    pub substream_id: u8,
    /// Rewritten 90 kHz PTS if this PES packet carried a PTS.
    pub pts_90k: Option<u64>,
    /// Offset of SPU payload bytes inside the 2048-byte pack (after the substream ID byte).
    pub spu_offset: usize,
    /// Length of SPU payload bytes in this pack.
    pub spu_len: usize,
}

/// Summary returned by [`rewrite_pack_timestamps`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PackRewriteInfo {
    pub scr_base: Option<u64>,
    pub scr_ext: u16,
    /// First rewritten PTS seen in any PES packet of this pack.
    pub first_pts: Option<u64>,
    pub subpicture: Option<SubpicturePacket>,
}

/// Read the MPEG-2 pack header SCR `(base_90k, ext_27m)`.
pub fn read_scr(pack: &[u8]) -> Option<(u64, u16)> {
    if pack.len() < 14 || pack[0..4] != [0x00, 0x00, 0x01, 0xBA] {
        return None;
    }
    // MPEG-2 pack header marker bits: `01xxx1xx`
    if (pack[4] & 0xC4) != 0x44 {
        return None;
    }
    let b4 = u64::from(pack[4]);
    let b5 = u64::from(pack[5]);
    let b6 = u64::from(pack[6]);
    let b7 = u64::from(pack[7]);
    let b8 = u64::from(pack[8]);
    let b9 = u64::from(pack[9]);

    let base = (((b4 >> 3) & 0x07) << 30)
        | ((b4 & 0x03) << 28)
        | (b5 << 20)
        | (((b6 >> 3) & 0x1F) << 15)
        | ((b6 & 0x03) << 13)
        | (b7 << 5)
        | ((b8 >> 3) & 0x1F);
    let ext = (((b8 & 0x03) << 7) | (b9 >> 1)) as u16;
    Some((base, ext))
}

/// Write an MPEG-2 pack header SCR `(base_90k, ext_27m)` into `pack[4..10]`.
pub fn write_scr(pack: &mut [u8], scr_base: u64, scr_ext: u16) {
    let base = scr_base & MASK_33;
    let ext = u64::from(scr_ext & 0x01FF);
    pack[4] = 0x44 | ((((base >> 30) & 0x07) << 3) as u8) | (((base >> 28) & 0x03) as u8);
    pack[5] = ((base >> 20) & 0xFF) as u8;
    pack[6] = 0x04 | ((((base >> 15) & 0x1F) << 3) as u8) | (((base >> 13) & 0x03) as u8);
    pack[7] = ((base >> 5) & 0xFF) as u8;
    pack[8] = 0x04 | (((base & 0x1F) << 3) as u8) | (((ext >> 7) & 0x03) as u8);
    pack[9] = (((ext & 0x7F) << 1) as u8) | 0x01;
}

/// Decode a 5-byte MPEG-2 PES PTS or DTS timestamp.
pub fn read_pts_dts(ts: &[u8]) -> Option<u64> {
    if ts.len() < 5 {
        return None;
    }
    let b0 = u64::from(ts[0]);
    let b1 = u64::from(ts[1]);
    let b2 = u64::from(ts[2]);
    let b3 = u64::from(ts[3]);
    let b4 = u64::from(ts[4]);
    let val = (((b0 >> 1) & 0x07) << 30)
        | (b1 << 22)
        | (((b2 >> 1) & 0x7F) << 15)
        | (b3 << 7)
        | ((b4 >> 1) & 0x7F);
    Some(val)
}

/// Encode a 33-bit PTS/DTS timestamp into 5 bytes with the 4-bit `prefix` (`0x20`, `0x30`, `0x10`).
pub fn write_pts_dts(ts: &mut [u8], prefix: u8, val: u64) {
    let v = val & MASK_33;
    ts[0] = (prefix & 0xF0) | ((((v >> 30) & 0x07) << 1) as u8) | 0x01;
    ts[1] = ((v >> 22) & 0xFF) as u8;
    ts[2] = ((((v >> 15) & 0x7F) << 1) as u8) | 0x01;
    ts[3] = ((v >> 7) & 0xFF) as u8;
    ts[4] = (((v & 0x7F) << 1) as u8) | 0x01;
}

/// Parse a DVD-Video NAV pack (pack header + system header + PCI + DSI).
/// Returns `None` if `pack` is not a NAV pack.
pub fn parse_nav_pack(pack: &[u8]) -> Option<NavPack> {
    let (scr_base, _) = read_scr(pack)?;
    let stuffing = usize::from(pack[13] & 0x07);
    let mut pos = 14 + stuffing;

    // Skip system header (0xBB) if present.
    if pos + 6 <= pack.len() && pack[pos..pos + 4] == [0x00, 0x00, 0x01, 0xBB] {
        let sys_len = usize::from(u16::from_be_bytes([pack[pos + 4], pack[pos + 5]]));
        pos = pos.checked_add(6 + sys_len)?;
    }

    // PCI packet: private_stream_2 (0xBF), substream id 0x00.
    if pos + 7 > pack.len() || pack[pos..pos + 4] != [0x00, 0x00, 0x01, 0xBF] {
        return None;
    }
    let pci_pes_len = usize::from(u16::from_be_bytes([pack[pos + 4], pack[pos + 5]]));
    if pack[pos + 6] != 0x00 {
        return None;
    }
    let pci_start = pos + 7;
    let pci_end = pos.checked_add(6 + pci_pes_len)?;
    if pci_end > pack.len() || pci_start + 0x18 > pci_end {
        return None;
    }

    let vobu_s_ptm = u32::from_be_bytes([
        pack[pci_start + 0x0C],
        pack[pci_start + 0x0D],
        pack[pci_start + 0x0E],
        pack[pci_start + 0x0F],
    ]);
    let vobu_e_ptm = u32::from_be_bytes([
        pack[pci_start + 0x10],
        pack[pci_start + 0x11],
        pack[pci_start + 0x12],
        pack[pci_start + 0x13],
    ]);
    let vobu_se_e_ptm = u32::from_be_bytes([
        pack[pci_start + 0x14],
        pack[pci_start + 0x15],
        pack[pci_start + 0x16],
        pack[pci_start + 0x17],
    ]);

    // DSI packet immediately follows PCI: private_stream_2 (0xBF), substream id 0x01.
    let dsi_pos = pci_end;
    if dsi_pos + 7 > pack.len() || pack[dsi_pos..dsi_pos + 4] != [0x00, 0x00, 0x01, 0xBF] {
        return None;
    }
    let dsi_pes_len = usize::from(u16::from_be_bytes([pack[dsi_pos + 4], pack[dsi_pos + 5]]));
    if pack[dsi_pos + 6] != 0x01 {
        return None;
    }
    let dsi_start = dsi_pos + 7;
    let dsi_end = dsi_pos.checked_add(6 + dsi_pes_len)?;
    if dsi_end > pack.len() || dsi_start + 0x2C > dsi_end {
        return None;
    }

    let nv_pck_lbn = u32::from_be_bytes([
        pack[dsi_start + 0x04],
        pack[dsi_start + 0x05],
        pack[dsi_start + 0x06],
        pack[dsi_start + 0x07],
    ]);
    let vobu_ea = u32::from_be_bytes([
        pack[dsi_start + 0x08],
        pack[dsi_start + 0x09],
        pack[dsi_start + 0x0A],
        pack[dsi_start + 0x0B],
    ]);
    let vob_id = u16::from_be_bytes([pack[dsi_start + 0x18], pack[dsi_start + 0x19]]);
    let cell_id = pack[dsi_start + 0x1B];

    // sml_pbi starts at offset 0x20 inside dsi_t.
    let sml_category = u16::from_be_bytes([pack[dsi_start + 0x20], pack[dsi_start + 0x21]]);
    let ilvu_ea = u32::from_be_bytes([
        pack[dsi_start + 0x22],
        pack[dsi_start + 0x23],
        pack[dsi_start + 0x24],
        pack[dsi_start + 0x25],
    ]);
    let ilvu_sa = u32::from_be_bytes([
        pack[dsi_start + 0x26],
        pack[dsi_start + 0x27],
        pack[dsi_start + 0x28],
        pack[dsi_start + 0x29],
    ]);
    let next_ilvu_size = u16::from_be_bytes([pack[dsi_start + 0x2A], pack[dsi_start + 0x2B]]);

    Some(NavPack {
        scr_base,
        vobu_s_ptm,
        vobu_e_ptm,
        vobu_se_e_ptm,
        nv_pck_lbn,
        vobu_ea,
        vob_id,
        cell_id,
        sml_category,
        ilvu_ea,
        ilvu_sa,
        next_ilvu_size,
    })
}

/// Returns `true` if any MPEG-2 PES packet in `pack` has `PES_scrambling_control != 0` (CSS).
pub fn is_css_scrambled(pack: &[u8]) -> bool {
    if pack.len() < 14 || pack[0..4] != [0x00, 0x00, 0x01, 0xBA] {
        return false;
    }
    let stuffing = usize::from(pack[13] & 0x07);
    let mut pos = 14 + stuffing;

    while pos + 6 <= pack.len() {
        if pack[pos..pos + 3] != [0x00, 0x00, 0x01] {
            break;
        }
        let stream_id = pack[pos + 3];
        let pes_len = usize::from(u16::from_be_bytes([pack[pos + 4], pack[pos + 5]]));
        if has_pes_header(stream_id) && pos + 9 <= pack.len() {
            let flags1 = pack[pos + 6];
            if (flags1 & 0xC0) == 0x80 && (flags1 & 0x30) != 0 {
                return true;
            }
        }
        let Some(next) = pos.checked_add(6 + pes_len) else {
            break;
        };
        if next <= pos {
            break;
        }
        pos = next;
    }
    false
}

/// Rewrite SCR, PTS and DTS in a 2048-byte MPEG-2 PS pack by adding `delta` (modulo `2^33`).
///
/// Returns `Error::Protected` if the pack still has CSS scrambling bits set.
pub fn rewrite_pack_timestamps(pack: &mut [u8; SECTOR], delta: u64) -> Result<PackRewriteInfo> {
    let mut info = PackRewriteInfo::default();

    let Some((old_scr, scr_ext)) = read_scr(pack) else {
        return Ok(info);
    };
    let new_scr = add_33(old_scr, delta);
    write_scr(pack, new_scr, scr_ext);
    info.scr_base = Some(new_scr);
    info.scr_ext = scr_ext;

    let stuffing = usize::from(pack[13] & 0x07);
    let mut pos = 14 + stuffing;

    while pos + 6 <= SECTOR {
        if pack[pos..pos + 3] != [0x00, 0x00, 0x01] {
            break;
        }
        let stream_id = pack[pos + 3];
        let pes_len = usize::from(u16::from_be_bytes([pack[pos + 4], pack[pos + 5]]));
        let Some(pkt_end) = pos.checked_add(6 + pes_len) else {
            break;
        };
        let clamped_end = pkt_end.min(SECTOR);

        if has_pes_header(stream_id) && pos + 9 <= clamped_end {
            let flags1 = pack[pos + 6];
            if (flags1 & 0xC0) == 0x80 {
                // PES_scrambling_control != 0 indicates CSS-encrypted payload.
                if (flags1 & 0x30) != 0 {
                    return Err(Error::Protected {
                        what: "DVD".to_owned(),
                        hint: css_install_hint().to_owned(),
                    });
                }

                let flags2 = pack[pos + 7];
                let header_data_len = usize::from(pack[pos + 8]);
                let pts_dts_flags = (flags2 >> 6) & 0x03;

                let mut rewritten_pts = None;
                if pts_dts_flags == 0x02 && header_data_len >= 5 && pos + 14 <= clamped_end {
                    if let Some(old_pts) = read_pts_dts(&pack[pos + 9..pos + 14]) {
                        let new_pts = add_33(old_pts, delta);
                        write_pts_dts(&mut pack[pos + 9..pos + 14], 0x20, new_pts);
                        rewritten_pts = Some(new_pts);
                    }
                } else if pts_dts_flags == 0x03 && header_data_len >= 10 && pos + 19 <= clamped_end
                {
                    if let Some(old_pts) = read_pts_dts(&pack[pos + 9..pos + 14]) {
                        let new_pts = add_33(old_pts, delta);
                        write_pts_dts(&mut pack[pos + 9..pos + 14], 0x30, new_pts);
                        rewritten_pts = Some(new_pts);
                    }
                    if let Some(old_dts) = read_pts_dts(&pack[pos + 14..pos + 19]) {
                        let new_dts = add_33(old_dts, delta);
                        write_pts_dts(&mut pack[pos + 14..pos + 19], 0x10, new_dts);
                    }
                }

                if info.first_pts.is_none() {
                    info.first_pts = rewritten_pts;
                }

                // Detect DVD subpicture stream in private_stream_1 (0xBD).
                if stream_id == 0xBD {
                    let payload_start = pos + 9 + header_data_len;
                    if payload_start < clamped_end {
                        let substream_id = pack[payload_start];
                        if (0x20..=0x3F).contains(&substream_id) {
                            let spu_offset = payload_start + 1;
                            let spu_len = clamped_end.saturating_sub(spu_offset);
                            info.subpicture = Some(SubpicturePacket {
                                substream_id,
                                pts_90k: rewritten_pts,
                                spu_offset,
                                spu_len,
                            });
                        }
                    }
                }
            }
        }

        if pkt_end <= pos {
            break;
        }
        pos = pkt_end;
    }

    Ok(info)
}

/// Shift SCR and any subpicture PES PTS in a copy of a pack so they sit on a 0-based timeline
/// (subtracting `base_ptm` from PTS and clamping SCR if earlier than `base_ptm`).
pub fn rebase_subpicture_pack(
    pack: &[u8; SECTOR],
    base_ptm: u64,
) -> ([u8; SECTOR], Option<u64>) {
    let mut out = *pack;
    if let Some((scr, ext)) = read_scr(&out) {
        let diff = signed_diff_33(scr, base_ptm);
        let new_scr = if diff >= 0 { diff as u64 } else { 0 };
        write_scr(&mut out, new_scr, ext);
    }

    let stuffing = usize::from(out[13] & 0x07);
    let mut pos = 14 + stuffing;
    let mut rebased_pts = None;

    while pos + 6 <= SECTOR {
        if out[pos..pos + 3] != [0x00, 0x00, 0x01] {
            break;
        }
        let stream_id = out[pos + 3];
        let pes_len = usize::from(u16::from_be_bytes([out[pos + 4], out[pos + 5]]));
        let Some(pkt_end) = pos.checked_add(6 + pes_len) else {
            break;
        };
        let clamped_end = pkt_end.min(SECTOR);

        if stream_id == 0xBD && pos + 9 <= clamped_end && (out[pos + 6] & 0xC0) == 0x80 {
            let flags2 = out[pos + 7];
            let header_data_len = usize::from(out[pos + 8]);
            let pts_dts_flags = (flags2 >> 6) & 0x03;
            if (pts_dts_flags == 0x02 || pts_dts_flags == 0x03)
                && header_data_len >= 5
                && pos + 14 <= clamped_end
                && let Some(pts) = read_pts_dts(&out[pos + 9..pos + 14])
            {
                let rel = sub_33(pts, base_ptm);
                let prefix = if pts_dts_flags == 0x03 { 0x30 } else { 0x20 };
                write_pts_dts(&mut out[pos + 9..pos + 14], prefix, rel);
                rebased_pts = Some(rel);
            }
        }

        if pkt_end <= pos {
            break;
        }
        pos = pkt_end;
    }

    (out, rebased_pts)
}

/// Build a valid 2048-byte MPEG-2 Program Stream padding pack with the given SCR.
pub fn make_padding_pack(scr_base: u64, scr_ext: u16) -> [u8; SECTOR] {
    let mut pack = [0xFFu8; SECTOR];
    pack[0..4].copy_from_slice(&[0x00, 0x00, 0x01, 0xBA]);
    write_scr(&mut pack, scr_base, scr_ext);
    // Standard DVD program_mux_rate (10.08 Mbps) with marker bits.
    pack[10..13].copy_from_slice(&[0x01, 0x89, 0xC3]);
    pack[13] = 0xF8; // 0 stuffing bytes
    // Padding stream (0xBE) filling the remaining 2028 bytes (0x07EC).
    pack[14..20].copy_from_slice(&[0x00, 0x00, 0x01, 0xBE, 0x07, 0xEC]);
    pack
}

fn has_pes_header(stream_id: u8) -> bool {
    stream_id == 0xBD || (0xC0..=0xEF).contains(&stream_id)
}
