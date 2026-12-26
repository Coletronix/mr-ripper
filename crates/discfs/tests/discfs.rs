//! Integration tests using synthetic UDF 1.02, UDF 2.50, ISO 9660, Joliet, and corrupted images.

use mrr_core::{DiscFs, Error, Extent, Result, SECTOR, SectorReader};
use mrr_discfs::FsKind;
use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex};

// ---------------------------------------------------------------------------
// Synthetic SectorReader helpers
// ---------------------------------------------------------------------------

type ReadLog = Arc<Mutex<Vec<(u64, usize)>>>;

#[derive(Clone)]
struct MemDisc {
    data: Vec<u8>,
    bad_sectors: HashSet<u64>,
    read_log: Option<ReadLog>,
}

impl MemDisc {
    fn new(sectors: usize) -> Self {
        Self {
            data: vec![0u8; sectors * SECTOR],
            bad_sectors: HashSet::new(),
            read_log: None,
        }
    }

    fn sector_mut(&mut self, lba: u64) -> &mut [u8] {
        let off = (lba as usize) * SECTOR;
        &mut self.data[off..off + SECTOR]
    }

    fn write_bytes(&mut self, lba: u64, bytes: &[u8]) {
        let off = (lba as usize) * SECTOR;
        self.data[off..off + bytes.len()].copy_from_slice(bytes);
    }

    fn mark_bad(&mut self, lba: u64) {
        self.bad_sectors.insert(lba);
    }

    fn with_log(mut self, log: ReadLog) -> Self {
        self.read_log = Some(log);
        self
    }
}

impl SectorReader for MemDisc {
    fn sector_count(&self) -> u64 {
        (self.data.len() / SECTOR) as u64
    }

    fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
        assert!(buf.len().is_multiple_of(SECTOR));
        let count = (buf.len() / SECTOR) as u64;
        if let Some(log) = &self.read_log {
            log.lock().unwrap().push((lba, buf.len()));
        }
        for s in lba..lba + count {
            if self.bad_sectors.contains(&s) {
                return Err(Error::BadSector {
                    lba: s,
                    reason: "injected test read error".to_owned(),
                });
            }
        }
        let start = (lba as usize) * SECTOR;
        let end = start + buf.len();
        if end > self.data.len() {
            return Err(Error::malformed(format!("read past end of synthetic disc at LBA {lba}")));
        }
        buf.copy_from_slice(&self.data[start..end]);
        Ok(())
    }
}

/// Virtual 100 GiB disc that stores metadata sectors in a small map and synthesizes deterministic
/// payload bytes for any high data LBA without allocating gigabytes of RAM.
struct VirtualHugeDisc {
    total_sectors: u64,
    overrides: std::collections::HashMap<u64, [u8; SECTOR]>,
    read_count: Arc<Mutex<usize>>,
}

impl VirtualHugeDisc {
    fn new(total_sectors: u64) -> Self {
        Self {
            total_sectors,
            overrides: std::collections::HashMap::new(),
            read_count: Arc::new(Mutex::new(0)),
        }
    }

    fn put_sector(&mut self, lba: u64, sector: [u8; SECTOR]) {
        self.overrides.insert(lba, sector);
    }

    fn synth_byte(lba: u64, byte_in_sector: usize) -> u8 {
        ((lba.wrapping_mul(31) ^ (byte_in_sector as u64).wrapping_mul(17)) & 0xFF) as u8
    }
}

impl SectorReader for VirtualHugeDisc {
    fn sector_count(&self) -> u64 {
        self.total_sectors
    }

    fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
        let count = (buf.len() / SECTOR) as u64;
        if lba + count > self.total_sectors {
            return Err(Error::malformed("read past virtual disc end"));
        }
        *self.read_count.lock().unwrap() += 1;
        for i in 0..count as usize {
            let cur_lba = lba + i as u64;
            let dst = &mut buf[i * SECTOR..(i + 1) * SECTOR];
            if let Some(sec) = self.overrides.get(&cur_lba) {
                dst.copy_from_slice(sec);
            } else {
                for (j, b) in dst.iter_mut().enumerate() {
                    *b = Self::synth_byte(cur_lba, j);
                }
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Synthetic UDF builder helpers
// ---------------------------------------------------------------------------

fn udf_crc(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            if crc & 0x8000 != 0 {
                crc = (crc << 1) ^ 0x1021;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

fn stamp_udf_tag(buf: &mut [u8], tag_id: u16, location: u32, crc_len: usize) {
    buf[0..2].copy_from_slice(&tag_id.to_le_bytes());
    buf[2..4].copy_from_slice(&2u16.to_le_bytes()); // descriptor version 2
    buf[4] = 0;
    buf[5] = 0;
    buf[6..8].copy_from_slice(&1u16.to_le_bytes()); // serial
    let crc = udf_crc(&buf[16..16 + crc_len]);
    buf[8..10].copy_from_slice(&crc.to_le_bytes());
    buf[10..12].copy_from_slice(&(crc_len as u16).to_le_bytes());
    buf[12..16].copy_from_slice(&location.to_le_bytes());
    let sum = buf[0..4]
        .iter()
        .chain(&buf[5..16])
        .fold(0u8, |a, &b| a.wrapping_add(b));
    buf[4] = sum;
}

fn write_dstring_latin1(dst: &mut [u8], s: &str) {
    dst.fill(0);
    if s.is_empty() {
        return;
    }
    dst[0] = 8;
    let bytes = s.as_bytes();
    dst[1..1 + bytes.len()].copy_from_slice(bytes);
    dst[dst.len() - 1] = (1 + bytes.len()) as u8;
}

fn encode_cs0_8(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + s.len());
    out.push(8);
    out.extend_from_slice(s.as_bytes());
    out
}

fn encode_cs0_16(s: &str) -> Vec<u8> {
    let mut out = vec![16];
    for unit in s.encode_utf16() {
        out.extend_from_slice(&unit.to_be_bytes());
    }
    out
}

fn encode_short_ad(ext_type: u8, len: u32, block: u32) -> [u8; 8] {
    let mut out = [0u8; 8];
    let lt = ((ext_type as u32) << 30) | (len & 0x3FFF_FFFF);
    out[0..4].copy_from_slice(&lt.to_le_bytes());
    out[4..8].copy_from_slice(&block.to_le_bytes());
    out
}

fn encode_long_ad(ext_type: u8, len: u32, block: u32, part_ref: u16) -> [u8; 16] {
    let mut out = [0u8; 16];
    let lt = ((ext_type as u32) << 30) | (len & 0x3FFF_FFFF);
    out[0..4].copy_from_slice(&lt.to_le_bytes());
    out[4..8].copy_from_slice(&block.to_le_bytes());
    out[8..10].copy_from_slice(&part_ref.to_le_bytes());
    out
}

fn build_avdp(lba: u32, main_loc: u32, main_len: u32, res_loc: u32, res_len: u32) -> [u8; SECTOR] {
    let mut s = [0u8; SECTOR];
    s[16..20].copy_from_slice(&main_len.to_le_bytes());
    s[20..24].copy_from_slice(&main_loc.to_le_bytes());
    s[24..28].copy_from_slice(&res_len.to_le_bytes());
    s[28..32].copy_from_slice(&res_loc.to_le_bytes());
    stamp_udf_tag(&mut s, 2, lba, 512 - 16);
    s
}

fn build_pvd(lba: u32, vol_id: &str) -> [u8; SECTOR] {
    let mut s = [0u8; SECTOR];
    s[16..20].copy_from_slice(&1u32.to_le_bytes());
    write_dstring_latin1(&mut s[24..56], vol_id);
    stamp_udf_tag(&mut s, 1, lba, 512 - 16);
    s
}

fn build_pd(lba: u32, part_num: u16, start_sector: u32, length_sectors: u32) -> [u8; SECTOR] {
    let mut s = [0u8; SECTOR];
    s[16..20].copy_from_slice(&2u32.to_le_bytes());
    s[22..24].copy_from_slice(&part_num.to_le_bytes());
    s[188..192].copy_from_slice(&start_sector.to_le_bytes());
    s[192..196].copy_from_slice(&length_sectors.to_le_bytes());
    stamp_udf_tag(&mut s, 5, lba, 512 - 16);
    s
}

fn build_lvd(
    lba: u32,
    label: &str,
    revision: u16,
    fsd_ad: [u8; 16],
    maps: &[Vec<u8>],
) -> [u8; SECTOR] {
    let mut s = [0u8; SECTOR];
    s[16..20].copy_from_slice(&3u32.to_le_bytes());
    write_dstring_latin1(&mut s[84..212], label);
    s[212..216].copy_from_slice(&(SECTOR as u32).to_le_bytes());
    s[217..236].copy_from_slice(b"*OSTA UDF Compliant");
    s[240..242].copy_from_slice(&revision.to_le_bytes());
    s[248..264].copy_from_slice(&fsd_ad);
    let mut off = 440usize;
    for m in maps {
        s[off..off + m.len()].copy_from_slice(m);
        off += m.len();
    }
    let map_len = (off - 440) as u32;
    s[264..268].copy_from_slice(&map_len.to_le_bytes());
    s[268..272].copy_from_slice(&(maps.len() as u32).to_le_bytes());
    stamp_udf_tag(&mut s, 6, lba, off - 16);
    s
}

fn build_td(lba: u32) -> [u8; SECTOR] {
    let mut s = [0u8; SECTOR];
    stamp_udf_tag(&mut s, 8, lba, 512 - 16);
    s
}

fn part_map_type1(part_num: u16) -> Vec<u8> {
    let mut m = vec![0u8; 6];
    m[0] = 1;
    m[1] = 6;
    m[2..4].copy_from_slice(&1u16.to_le_bytes());
    m[4..6].copy_from_slice(&part_num.to_le_bytes());
    m
}

fn part_map_sparable(part_num: u16) -> Vec<u8> {
    let mut m = vec![0u8; 64];
    m[0] = 2;
    m[1] = 64;
    let ident = b"*UDF Sparable Partition";
    m[5..5 + ident.len()].copy_from_slice(ident);
    m[36..38].copy_from_slice(&1u16.to_le_bytes());
    m[38..40].copy_from_slice(&part_num.to_le_bytes());
    m
}

fn part_map_metadata(part_num: u16, meta_loc: u32, mirror_loc: u32) -> Vec<u8> {
    let mut m = vec![0u8; 64];
    m[0] = 2;
    m[1] = 64;
    let ident = b"*UDF Metadata Partition";
    m[5..5 + ident.len()].copy_from_slice(ident);
    m[36..38].copy_from_slice(&1u16.to_le_bytes());
    m[38..40].copy_from_slice(&part_num.to_le_bytes());
    m[40..44].copy_from_slice(&meta_loc.to_le_bytes());
    m[44..48].copy_from_slice(&mirror_loc.to_le_bytes());
    m[48..52].copy_from_slice(&u32::MAX.to_le_bytes()); // no bitmap
    m[52..56].copy_from_slice(&1u32.to_le_bytes());
    m[56..58].copy_from_slice(&1u16.to_le_bytes());
    m[58] = 1; // duplicate flag
    m
}

fn build_fsd(block: u32, root_icb: [u8; 16]) -> [u8; SECTOR] {
    let mut s = [0u8; SECTOR];
    s[400..416].copy_from_slice(&root_icb);
    stamp_udf_tag(&mut s, 256, block, 512 - 16);
    s
}

fn build_fe(block: u32, file_type: u8, ad_kind: u16, info_len: u64, ad_bytes: &[u8]) -> [u8; SECTOR] {
    let mut s = [0u8; SECTOR];
    s[27] = file_type;
    s[34..36].copy_from_slice(&ad_kind.to_le_bytes());
    s[56..64].copy_from_slice(&info_len.to_le_bytes());
    s[172..176].copy_from_slice(&(ad_bytes.len() as u32).to_le_bytes());
    s[176..176 + ad_bytes.len()].copy_from_slice(ad_bytes);
    stamp_udf_tag(&mut s, 261, block, 176 + ad_bytes.len() - 16);
    s
}

fn build_efe(block: u32, file_type: u8, ad_kind: u16, info_len: u64, ad_bytes: &[u8]) -> [u8; SECTOR] {
    let mut s = [0u8; SECTOR];
    s[27] = file_type;
    s[34..36].copy_from_slice(&ad_kind.to_le_bytes());
    s[56..64].copy_from_slice(&info_len.to_le_bytes());
    s[64..72].copy_from_slice(&info_len.to_le_bytes());
    s[212..216].copy_from_slice(&(ad_bytes.len() as u32).to_le_bytes());
    s[216..216 + ad_bytes.len()].copy_from_slice(ad_bytes);
    stamp_udf_tag(&mut s, 266, block, 216 + ad_bytes.len() - 16);
    s
}

fn build_aed(block: u32, prev_loc: u32, ad_bytes: &[u8]) -> [u8; SECTOR] {
    let mut s = [0u8; SECTOR];
    s[16..20].copy_from_slice(&prev_loc.to_le_bytes());
    s[20..24].copy_from_slice(&(ad_bytes.len() as u32).to_le_bytes());
    s[24..24 + ad_bytes.len()].copy_from_slice(ad_bytes);
    stamp_udf_tag(&mut s, 258, block, 24 + ad_bytes.len() - 16);
    s
}

fn build_fid(location: u32, characteristics: u8, cs0_name: &[u8], icb: [u8; 16]) -> Vec<u8> {
    let raw_len = 38 + cs0_name.len();
    let padded_len = raw_len.div_ceil(4) * 4;
    let mut fid = vec![0u8; padded_len];
    fid[16..18].copy_from_slice(&1u16.to_le_bytes());
    fid[18] = characteristics;
    fid[19] = cs0_name.len() as u8;
    fid[20..36].copy_from_slice(&icb);
    fid[36..38].copy_from_slice(&0u16.to_le_bytes());
    fid[38..38 + cs0_name.len()].copy_from_slice(cs0_name);
    stamp_udf_tag(&mut fid, 257, location, padded_len - 16);
    fid
}

// ---------------------------------------------------------------------------
// Synthetic ISO 9660 / Joliet builder helpers
// ---------------------------------------------------------------------------

fn write_both_u16(dst: &mut [u8], val: u16) {
    dst[0..2].copy_from_slice(&val.to_le_bytes());
    dst[2..4].copy_from_slice(&val.to_be_bytes());
}

fn write_both_u32(dst: &mut [u8], val: u32) {
    dst[0..4].copy_from_slice(&val.to_le_bytes());
    dst[4..8].copy_from_slice(&val.to_be_bytes());
}

fn build_iso_dir_record(lba: u32, len: u32, flags: u8, ident: &[u8]) -> Vec<u8> {
    let mut rec_len = 33 + ident.len();
    if !rec_len.is_multiple_of(2) {
        rec_len += 1;
    }
    let mut rec = vec![0u8; rec_len];
    rec[0] = rec_len as u8;
    write_both_u32(&mut rec[2..10], lba);
    write_both_u32(&mut rec[10..18], len);
    rec[25] = flags;
    write_both_u16(&mut rec[28..32], 1);
    rec[32] = ident.len() as u8;
    rec[33..33 + ident.len()].copy_from_slice(ident);
    rec
}

fn build_iso_vd(vd_type: u8, label_bytes: &[u8], escape: Option<&[u8; 3]>, root_lba: u32, root_len: u32) -> [u8; SECTOR] {
    let mut s = [0u8; SECTOR];
    s[0] = vd_type;
    s[1..6].copy_from_slice(b"CD001");
    s[6] = 1;
    let copy_len = label_bytes.len().min(32);
    s[40..40 + copy_len].copy_from_slice(&label_bytes[..copy_len]);
    if vd_type == 1 {
        for b in &mut s[40 + copy_len..72] {
            *b = b' ';
        }
    }
    write_both_u32(&mut s[80..88], 200);
    if let Some(esc) = escape {
        s[88..91].copy_from_slice(esc);
    }
    write_both_u16(&mut s[120..124], 1);
    write_both_u16(&mut s[124..128], 1);
    write_both_u16(&mut s[128..132], SECTOR as u16);
    let root_rec = build_iso_dir_record(root_lba, root_len, 0x02, &[0x00]);
    s[156..156 + root_rec.len()].copy_from_slice(&root_rec);
    s
}

fn build_iso_terminator() -> [u8; SECTOR] {
    let mut s = [0u8; SECTOR];
    s[0] = 255;
    s[1..6].copy_from_slice(b"CD001");
    s[6] = 1;
    s
}

// ---------------------------------------------------------------------------
// 1. UDF 1.02: Short ADs, embedded data, CS0 (8 & 16 bit), Reserve VDS, Anchor fallback, Sparable
// ---------------------------------------------------------------------------

fn build_udf_102_disc(use_sparable: bool) -> (MemDisc, Vec<u8>) {
    // Layout (400 sectors):
    //   Main VDS: 32..36 (PVD, PD, LVD, TD)
    //   Reserve VDS: 64..68 (PVD, PD, LVD, TD)
    //   AVDP: 256 and 399 (N)
    //   Partition 0: starts at sector 100, length 250
    //     block 0 (LBA 100): FSD -> root ICB at block 1
    //     block 1 (LBA 101): Root Dir FE (inline FIDs: parent, deleted, embedded.txt, VIDEO_TS, Café_日本.txt)
    //     block 2 (LBA 102): embedded.txt FE (ad_kind = 3 inline)
    //     block 3 (LBA 103): VIDEO_TS Dir FE (short AD -> block 4)
    //     block 4 (LBA 104): VIDEO_TS Dir FIDs (VIDEO_TS.IFO)
    //     block 5 (LBA 105): VIDEO_TS.IFO FE (short AD -> blocks 10..13, 5000 bytes)
    //     block 6 (LBA 106): Café_日本.txt FE (inline)
    //     blocks 10..13 (LBA 110..113): VIDEO_TS.IFO data (5000 bytes)
    let mut disc = MemDisc::new(400);
    let part_start = 100u32;
    let map = if use_sparable {
        part_map_sparable(0)
    } else {
        part_map_type1(0)
    };
    let fsd_ad = encode_long_ad(0, SECTOR as u32, 0, 0);

    for vds_start in [32u32, 64u32] {
        disc.sector_mut(u64::from(vds_start))
            .copy_from_slice(&build_pvd(vds_start, "PVD_BACKUP_NAME"));
        disc.sector_mut(u64::from(vds_start + 1))
            .copy_from_slice(&build_pd(vds_start + 1, 0, part_start, 250));
        disc.sector_mut(u64::from(vds_start + 2))
            .copy_from_slice(&build_lvd(vds_start + 2, "MY_DVD_102", 0x0102, fsd_ad, std::slice::from_ref(&map)));
        disc.sector_mut(u64::from(vds_start + 3))
            .copy_from_slice(&build_td(vds_start + 3));
    }

    disc.sector_mut(256)
        .copy_from_slice(&build_avdp(256, 32, 4 * SECTOR as u32, 64, 4 * SECTOR as u32));
    disc.sector_mut(399)
        .copy_from_slice(&build_avdp(399, 32, 4 * SECTOR as u32, 64, 4 * SECTOR as u32));

    // FSD at block 0 -> root at block 1
    disc.sector_mut(u64::from(part_start))
        .copy_from_slice(&build_fsd(0, encode_long_ad(0, SECTOR as u32, 1, 0)));

    // Root directory FIDs (embedded in root FE)
    let mut root_fids = Vec::new();
    root_fids.extend(build_fid(1, 0x0A, &[], encode_long_ad(0, SECTOR as u32, 1, 0))); // parent
    root_fids.extend(build_fid(1, 0x04, &encode_cs0_8("DELETED.TMP"), encode_long_ad(0, SECTOR as u32, 99, 0)));
    root_fids.extend(build_fid(1, 0x00, &encode_cs0_8("embedded.txt"), encode_long_ad(0, SECTOR as u32, 2, 0)));
    root_fids.extend(build_fid(1, 0x02, &encode_cs0_8("VIDEO_TS"), encode_long_ad(0, SECTOR as u32, 3, 0)));
    root_fids.extend(build_fid(1, 0x00, &encode_cs0_16("Café_日本.txt"), encode_long_ad(0, SECTOR as u32, 6, 0)));
    disc.sector_mut(u64::from(part_start + 1))
        .copy_from_slice(&build_fe(1, 4, 3, root_fids.len() as u64, &root_fids));

    // embedded.txt (inline data)
    let embedded_payload = b"hello embedded udf 1.02!";
    disc.sector_mut(u64::from(part_start + 2))
        .copy_from_slice(&build_fe(2, 5, 3, embedded_payload.len() as u64, embedded_payload));

    // VIDEO_TS directory (short AD -> block 4)
    let mut vts_fids = Vec::new();
    vts_fids.extend(build_fid(4, 0x0A, &[], encode_long_ad(0, SECTOR as u32, 1, 0)));
    vts_fids.extend(build_fid(4, 0x00, &encode_cs0_8("VIDEO_TS.IFO"), encode_long_ad(0, SECTOR as u32, 5, 0)));
    let vts_ad = encode_short_ad(0, vts_fids.len() as u32, 4);
    disc.sector_mut(u64::from(part_start + 3))
        .copy_from_slice(&build_fe(3, 4, 0, vts_fids.len() as u64, &vts_ad));
    disc.write_bytes(u64::from(part_start + 4), &vts_fids);

    // VIDEO_TS.IFO (short AD -> blocks 10..13, 5000 bytes)
    let ifo_payload: Vec<u8> = (0..5000usize).map(|i| ((i * 7 + 3) & 0xFF) as u8).collect();
    let ifo_ad = encode_short_ad(0, ifo_payload.len() as u32, 10);
    disc.sector_mut(u64::from(part_start + 5))
        .copy_from_slice(&build_fe(5, 5, 0, ifo_payload.len() as u64, &ifo_ad));
    disc.write_bytes(u64::from(part_start + 10), &ifo_payload);

    // Café_日本.txt (inline)
    let uni_payload = b"unicode cs0 16-bit";
    disc.sector_mut(u64::from(part_start + 6))
        .copy_from_slice(&build_fe(6, 5, 3, uni_payload.len() as u64, uni_payload));

    (disc, ifo_payload)
}

#[test]
fn udf_102_short_ads_embedded_cs0_and_static_reader() {
    let (disc, expected_ifo) = build_udf_102_disc(false);
    let mut fs = mrr_discfs::open(Box::new(disc)).expect("mount UDF 1.02");

    assert_eq!(fs.kind(), FsKind::Udf);
    assert_eq!(fs.udf_revision(), Some(0x0102));
    assert_eq!(fs.volume_label(), "MY_DVD_102");

    let root = fs.list("/").expect("list root");
    let names: Vec<&str> = root.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec!["Café_日本.txt", "VIDEO_TS", "embedded.txt"]);
    assert!(root.iter().find(|e| e.name == "VIDEO_TS").unwrap().is_dir);
    assert_eq!(root.iter().find(|e| e.name == "embedded.txt").unwrap().size, 24);

    // Embedded file read, seek, and extents
    assert_eq!(fs.size("EMBEDDED.TXT").unwrap(), 24);
    assert_eq!(fs.extents("/embedded.txt").unwrap(), Some(Vec::new()));
    let mut emb = fs.open("/embedded.txt").unwrap();
    let mut buf = Vec::new();
    emb.read_to_end(&mut buf).unwrap();
    assert_eq!(buf, b"hello embedded udf 1.02!");
    emb.seek(SeekFrom::Start(6)).unwrap();
    let mut slice = [0u8; 8];
    emb.read_exact(&mut slice).unwrap();
    assert_eq!(&slice, b"embedded");

    // 16-bit CS0 filename
    assert_eq!(fs.read("café_日本.txt").unwrap(), b"unicode cs0 16-bit");

    // Short AD file in subdirectory (case-insensitive)
    assert_eq!(fs.size("video_ts/video_ts.ifo").unwrap(), 5000);
    assert_eq!(
        fs.extents("/VIDEO_TS/VIDEO_TS.IFO").unwrap(),
        Some(vec![Extent { lba: 110, bytes: 5000 }])
    );
    assert_eq!(fs.read("/video_ts/VIDEO_TS.ifo").unwrap(), expected_ifo);

    // Verify opened reader is 'static and survives dropping `fs`.
    let mut reader = fs.open("/VIDEO_TS/VIDEO_TS.IFO").unwrap();
    drop(fs);
    reader.seek(SeekFrom::Start(2040)).unwrap();
    let mut window = [0u8; 32];
    reader.read_exact(&mut window).unwrap();
    assert_eq!(&window[..], &expected_ifo[2040..2072]);
}

#[test]
fn udf_102_reserve_vds_anchor_n_and_sparable_partition() {
    let (mut disc, expected_ifo) = build_udf_102_disc(true);
    // Corrupt anchor at 256 so it must use anchor at N (399), and break Main VDS so it uses Reserve VDS!
    disc.mark_bad(256);
    disc.mark_bad(32);

    let mut fs = mrr_discfs::open(Box::new(disc)).expect("mount via anchor N and reserve VDS");
    assert_eq!(fs.kind(), FsKind::Udf);
    assert_eq!(fs.volume_label(), "MY_DVD_102");
    assert_eq!(fs.read("VIDEO_TS/VIDEO_TS.IFO").unwrap(), expected_ifo);
}

// ---------------------------------------------------------------------------
// 2. UDF 2.50: Metadata Partition, EFE, and Mirror fallback
// ---------------------------------------------------------------------------

fn build_udf_250_disc() -> (MemDisc, Vec<u8>, Vec<u8>) {
    // Layout (500 sectors):
    //   VDS: 32..36 (PVD, PD, LVD, TD), AVDP at 256
    //   Physical partition 0: start 100, length 350
    //     Main Metadata File EFE:   phys block 0 (LBA 100) -> data at phys blocks 10..18 (8 blocks)
    //     Mirror Metadata File EFE: phys block 1 (LBA 101) -> data at phys blocks 30..38 (8 blocks)
    //     Main stream payload:      phys blocks 100..104 (LBA 200..204, 7000 bytes)
    //
    //   Metadata Partition (part_ref 1, blocks 0..8):
    //     meta block 0: FSD -> root EFE at (part_ref 1, block 1)
    //     meta block 1: Root Dir EFE (inline FID: BDMV -> meta block 2)
    //     meta block 2: BDMV Dir EFE (inline FIDs: index.bdmv -> meta block 3, STREAM -> meta block 4)
    //     meta block 3: index.bdmv EFE (Short AD -> meta block 6, 300 bytes)
    //     meta block 4: STREAM Dir EFE (inline FID: 00000.m2ts -> meta block 5)
    //     meta block 5: 00000.m2ts EFE (Long AD -> part_ref 0, phys block 100, 7000 bytes)
    //     meta block 6: index.bdmv payload (300 bytes)
    let mut disc = MemDisc::new(500);
    let part_start = 100u32;

    let maps = vec![part_map_type1(0), part_map_metadata(0, 0, 1)];
    let fsd_ad = encode_long_ad(0, SECTOR as u32, 0, 1); // FSD in metadata partition (part_ref 1)!

    disc.sector_mut(32).copy_from_slice(&build_pvd(32, "BD_PVD"));
    disc.sector_mut(33).copy_from_slice(&build_pd(33, 0, part_start, 350));
    disc.sector_mut(34)
        .copy_from_slice(&build_lvd(34, "BLURAY_250", 0x0250, fsd_ad, &maps));
    disc.sector_mut(35).copy_from_slice(&build_td(35));
    disc.sector_mut(256)
        .copy_from_slice(&build_avdp(256, 32, 4 * SECTOR as u32, 32, 4 * SECTOR as u32));

    let meta_bytes = 8 * SECTOR as u64;
    let main_meta_ad = encode_short_ad(0, meta_bytes as u32, 10);
    let mirror_meta_ad = encode_short_ad(0, meta_bytes as u32, 30);

    disc.sector_mut(u64::from(part_start))
        .copy_from_slice(&build_efe(0, 250, 0, meta_bytes, &main_meta_ad));
    disc.sector_mut(u64::from(part_start + 1))
        .copy_from_slice(&build_efe(1, 251, 0, meta_bytes, &mirror_meta_ad));

    // Build identical 8-block metadata image and write to both Main (110..118) and Mirror (130..138).
    let index_payload: Vec<u8> = b"INDX0200".iter().copied().cycle().take(300).collect();
    let m2ts_payload: Vec<u8> = (0..7000usize).map(|i| ((i * 13 + 5) & 0xFF) as u8).collect();

    let mut meta = vec![0u8; 8 * SECTOR];
    meta[0..SECTOR].copy_from_slice(&build_fsd(0, encode_long_ad(0, SECTOR as u32, 1, 1)));

    let root_fids = build_fid(1, 0x02, &encode_cs0_8("BDMV"), encode_long_ad(0, SECTOR as u32, 2, 1));
    meta[SECTOR..2 * SECTOR].copy_from_slice(&build_efe(1, 4, 3, root_fids.len() as u64, &root_fids));

    let mut bdmv_fids = Vec::new();
    bdmv_fids.extend(build_fid(2, 0x00, &encode_cs0_8("index.bdmv"), encode_long_ad(0, SECTOR as u32, 3, 1)));
    bdmv_fids.extend(build_fid(2, 0x02, &encode_cs0_8("STREAM"), encode_long_ad(0, SECTOR as u32, 4, 1)));
    meta[2 * SECTOR..3 * SECTOR].copy_from_slice(&build_efe(2, 4, 3, bdmv_fids.len() as u64, &bdmv_fids));

    let idx_ad = encode_short_ad(0, index_payload.len() as u32, 6);
    meta[3 * SECTOR..4 * SECTOR].copy_from_slice(&build_efe(3, 5, 0, index_payload.len() as u64, &idx_ad));

    let stream_fids = build_fid(4, 0x00, &encode_cs0_8("00000.m2ts"), encode_long_ad(0, SECTOR as u32, 5, 1));
    meta[4 * SECTOR..5 * SECTOR].copy_from_slice(&build_efe(4, 4, 3, stream_fids.len() as u64, &stream_fids));

    let m2ts_ad = encode_long_ad(0, m2ts_payload.len() as u32, 100, 0); // part_ref 0 (physical)!
    meta[5 * SECTOR..6 * SECTOR].copy_from_slice(&build_efe(5, 5, 1, m2ts_payload.len() as u64, &m2ts_ad));

    meta[6 * SECTOR..6 * SECTOR + index_payload.len()].copy_from_slice(&index_payload);

    disc.write_bytes(u64::from(part_start + 10), &meta);
    disc.write_bytes(u64::from(part_start + 30), &meta);
    disc.write_bytes(u64::from(part_start + 100), &m2ts_payload);

    (disc, index_payload, m2ts_payload)
}

#[test]
fn udf_250_metadata_partition_healthy() {
    let (disc, index_payload, m2ts_payload) = build_udf_250_disc();
    let mut fs = mrr_discfs::open(Box::new(disc)).expect("mount UDF 2.50");

    assert_eq!(fs.kind(), FsKind::Udf);
    assert_eq!(fs.udf_revision(), Some(0x0250));
    assert_eq!(fs.volume_label(), "BLURAY_250");
    assert_eq!(fs.read("BDMV/index.bdmv").unwrap(), index_payload);
    assert_eq!(fs.read("bdmv/stream/00000.M2TS").unwrap(), m2ts_payload);
    assert_eq!(
        fs.extents("/BDMV/STREAM/00000.m2ts").unwrap(),
        Some(vec![Extent { lba: 200, bytes: 7000 }])
    );
    // index.bdmv lives in main metadata block 6 -> physical LBA 116
    assert_eq!(
        fs.extents("/BDMV/index.bdmv").unwrap(),
        Some(vec![Extent { lba: 116, bytes: 300 }])
    );
}

#[test]
fn udf_250_metadata_mirror_fallback_when_main_efe_unreadable() {
    let (mut disc, index_payload, m2ts_payload) = build_udf_250_disc();
    // Main Metadata File EFE at LBA 100 is unreadable!
    disc.mark_bad(100);

    let mut fs = mrr_discfs::open(Box::new(disc)).expect("mount UDF 2.50 via mirror");
    assert_eq!(fs.kind(), FsKind::Udf);
    assert_eq!(fs.read("BDMV/index.bdmv").unwrap(), index_payload);
    assert_eq!(fs.read("BDMV/STREAM/00000.m2ts").unwrap(), m2ts_payload);
    // index.bdmv should now come from mirror metadata block 6 -> physical LBA 136
    assert_eq!(
        fs.extents("/BDMV/index.bdmv").unwrap(),
        Some(vec![Extent { lba: 136, bytes: 300 }])
    );
}

#[test]
fn udf_250_metadata_mirror_fallback_when_main_data_block_corrupt() {
    let (mut disc, index_payload, m2ts_payload) = build_udf_250_disc();
    // Main Metadata File EFE (LBA 100) is readable, but its BDMV dir block (LBA 112) is unreadable!
    disc.mark_bad(112);

    let mut fs = mrr_discfs::open(Box::new(disc)).expect("mount UDF 2.50");
    // Listing BDMV hits bad LBA 112 and transparently switches to mirror!
    assert_eq!(fs.read("BDMV/index.bdmv").unwrap(), index_payload);
    assert_eq!(fs.read("BDMV/STREAM/00000.m2ts").unwrap(), m2ts_payload);
    assert_eq!(
        fs.extents("/BDMV/index.bdmv").unwrap(),
        Some(vec![Extent { lba: 136, bytes: 300 }])
    );
}

// ---------------------------------------------------------------------------
// 3. Many extents + chained AED continuations + sparse run + read-ahead + 90 GB seek
// ---------------------------------------------------------------------------

#[test]
fn udf_many_extents_with_chained_aed_and_sparse_hole() {
    // Build a UDF 1.02 disc with a file having 30 non-contiguous extents + 1 sparse extent
    // split across the FE + 2 chained Allocation Extent Descriptors (AED, tag 258).
    let mut disc = MemDisc::new(600);
    let part_start = 100u32;
    let fsd_ad = encode_long_ad(0, SECTOR as u32, 0, 0);

    disc.sector_mut(32).copy_from_slice(&build_pvd(32, "AED_DISC"));
    disc.sector_mut(33).copy_from_slice(&build_pd(33, 0, part_start, 450));
    disc.sector_mut(34)
        .copy_from_slice(&build_lvd(34, "AED_DISC", 0x0102, fsd_ad, &[part_map_type1(0)]));
    disc.sector_mut(35).copy_from_slice(&build_td(35));
    disc.sector_mut(256)
        .copy_from_slice(&build_avdp(256, 32, 4 * SECTOR as u32, 32, 4 * SECTOR as u32));

    disc.sector_mut(u64::from(part_start))
        .copy_from_slice(&build_fsd(0, encode_long_ad(0, SECTOR as u32, 1, 0)));

    let root_fids = build_fid(1, 0x00, &encode_cs0_8("fragmented.bin"), encode_long_ad(0, SECTOR as u32, 2, 0));
    disc.sector_mut(u64::from(part_start + 1))
        .copy_from_slice(&build_fe(1, 4, 3, root_fids.len() as u64, &root_fids));

    // Place 30 non-contiguous 1-sector extents (separated by 2 blocks each: 20, 22, 24, ..., 78)
    // plus 1 sparse hole of 1 sector in the middle, and a partial final extent (777 bytes).
    let mut expected = Vec::new();
    let mut ads_fe = Vec::new();
    let mut ads_aed1 = Vec::new();
    let mut ads_aed2 = Vec::new();

    for i in 0..30u32 {
        let block = 20 + i * 2; // non-contiguous!
        let len = if i == 29 { 777 } else { SECTOR as u32 };
        let chunk: Vec<u8> = (0..len as usize)
            .map(|j| ((i as usize * 29 + j) & 0xFF) as u8)
            .collect();
        disc.write_bytes(u64::from(part_start + block), &chunk);
        expected.extend_from_slice(&chunk);

        let ad = encode_long_ad(0, len, block, 0);
        if i < 10 {
            ads_fe.extend_from_slice(&ad);
        } else if i < 20 {
            if i == 15 {
                // Insert a 1-sector unallocated/sparse run (extent_type = 2) that must read as zeros.
                ads_aed1.extend_from_slice(&encode_long_ad(2, SECTOR as u32, 0, 0));
                expected.splice(expected.len() - chunk.len()..expected.len() - chunk.len(), vec![0u8; SECTOR]);
            }
            ads_aed1.extend_from_slice(&ad);
        } else {
            ads_aed2.extend_from_slice(&ad);
        }
    }

    // Chain FE -> AED1 (block 5) -> AED2 (block 6)
    ads_fe.extend_from_slice(&encode_long_ad(3, SECTOR as u32, 5, 0));
    ads_aed1.extend_from_slice(&encode_long_ad(3, SECTOR as u32, 6, 0));

    disc.sector_mut(u64::from(part_start + 2))
        .copy_from_slice(&build_fe(2, 5, 1, expected.len() as u64, &ads_fe));
    disc.sector_mut(u64::from(part_start + 5))
        .copy_from_slice(&build_aed(5, 2, &ads_aed1));
    disc.sector_mut(u64::from(part_start + 6))
        .copy_from_slice(&build_aed(6, 5, &ads_aed2));

    let mut fs = mrr_discfs::open(Box::new(disc)).expect("mount fragmented UDF");
    assert_eq!(fs.size("/fragmented.bin").unwrap(), expected.len() as u64);

    let extents = fs.extents("/fragmented.bin").unwrap().unwrap();
    assert_eq!(extents.len(), 30);
    assert_eq!(extents[0], Extent { lba: 120, bytes: SECTOR as u64 });
    assert_eq!(extents[29], Extent { lba: 178, bytes: 777 });

    // Full sequential read
    let actual = fs.read("/fragmented.bin").unwrap();
    assert_eq!(actual, expected);

    // Random seeks across extents, sparse region, and back
    let mut f = fs.open("/fragmented.bin").unwrap();
    for &pos in &[
        0usize,
        15 * SECTOR + 100, // inside sparse zero hole
        16 * SECTOR - 10,  // straddling sparse -> allocated boundary
        expected.len() - 50,
        7 * SECTOR + 512,
        25 * SECTOR + 13,
    ] {
        f.seek(SeekFrom::Start(pos as u64)).unwrap();
        let mut buf = [0u8; 40];
        let want = (expected.len() - pos).min(buf.len());
        f.read_exact(&mut buf[..want]).unwrap();
        assert_eq!(&buf[..want], &expected[pos..pos + want], "mismatch at pos {pos}");
    }

    // SeekFrom::End and negative seek check
    f.seek(SeekFrom::End(-16)).unwrap();
    let mut tail = [0u8; 16];
    f.read_exact(&mut tail).unwrap();
    assert_eq!(&tail[..], &expected[expected.len() - 16..]);
    assert!(f.seek(SeekFrom::Start(expected.len() as u64 + 100)).is_ok());
    assert_eq!(f.read(&mut tail).unwrap(), 0);
    assert!(f.seek(SeekFrom::Current(-(expected.len() as i64) - 200)).is_err());
}

#[test]
fn readahead_batches_small_reads_and_direct_reads_large_aligned_buffers() {
    // 256 KiB contiguous file (128 sectors) at LBA 110..238
    let mut disc = MemDisc::new(400);
    let part_start = 100u32;
    let fsd_ad = encode_long_ad(0, SECTOR as u32, 0, 0);

    disc.sector_mut(32).copy_from_slice(&build_pvd(32, "RA"));
    disc.sector_mut(33).copy_from_slice(&build_pd(33, 0, part_start, 250));
    disc.sector_mut(34)
        .copy_from_slice(&build_lvd(34, "RA", 0x0102, fsd_ad, &[part_map_type1(0)]));
    disc.sector_mut(35).copy_from_slice(&build_td(35));
    disc.sector_mut(256)
        .copy_from_slice(&build_avdp(256, 32, 4 * SECTOR as u32, 32, 4 * SECTOR as u32));
    disc.sector_mut(u64::from(part_start))
        .copy_from_slice(&build_fsd(0, encode_long_ad(0, SECTOR as u32, 1, 0)));

    let root_fids = build_fid(1, 0x00, &encode_cs0_8("clip.m2ts"), encode_long_ad(0, SECTOR as u32, 2, 0));
    disc.sector_mut(u64::from(part_start + 1))
        .copy_from_slice(&build_fe(1, 4, 3, root_fids.len() as u64, &root_fids));

    let payload_len = 128 * SECTOR; // 256 KiB
    let payload: Vec<u8> = (0..payload_len).map(|i| ((i * 11) & 0xFF) as u8).collect();
    let ad = encode_short_ad(0, payload_len as u32, 10);
    disc.sector_mut(u64::from(part_start + 2))
        .copy_from_slice(&build_fe(2, 5, 0, payload_len as u64, &ad));
    disc.write_bytes(u64::from(part_start + 10), &payload);

    let log = Arc::new(Mutex::new(Vec::new()));
    let mut fs = mrr_discfs::open(Box::new(disc.with_log(Arc::clone(&log)))).unwrap();

    // Small 192-byte packet reads across 256 KiB must batch into >= 64 KiB (128 KiB) sector reads!
    let mut f = fs.open("/clip.m2ts").unwrap();
    log.lock().unwrap().clear();
    let mut got = Vec::new();
    let mut pkt = [0u8; 192];
    loop {
        let n = f.read(&mut pkt).unwrap();
        if n == 0 {
            break;
        }
        got.extend_from_slice(&pkt[..n]);
    }
    assert_eq!(got, payload);
    let small_read_ops = log.lock().unwrap().clone();
    assert_eq!(small_read_ops.len(), 2, "256 KiB should be read in two 128 KiB read-aheads: {small_read_ops:?}");
    assert!(small_read_ops.iter().all(|&(_, bytes)| bytes >= 64 * 1024));

    // Large aligned 256 KiB read should bypass the read-ahead buffer in a single direct read!
    let mut f2 = fs.open("/clip.m2ts").unwrap();
    log.lock().unwrap().clear();
    let mut big = vec![0u8; payload_len];
    f2.read_exact(&mut big).unwrap();
    assert_eq!(big, payload);
    let direct_ops = log.lock().unwrap().clone();
    assert_eq!(direct_ops, vec![(110, payload_len)]);
}

#[test]
fn huge_90gb_udf_file_with_100_extents_seeks_in_log_n() {
    // 50,000,000 sectors (~95.4 GiB) virtual disc with a 90 GiB file split across 100 non-contiguous
    // ~900 MiB extents chained through an AED!
    let total_sectors = 50_000_000u64;
    let mut disc = VirtualHugeDisc::new(total_sectors);
    let part_start = 1000u32;
    let fsd_ad = encode_long_ad(0, SECTOR as u32, 0, 0);

    disc.put_sector(32, build_pvd(32, "UHD_90GB"));
    disc.put_sector(33, build_pd(33, 0, part_start, 49_000_000));
    disc.put_sector(34, build_lvd(34, "UHD_90GB", 0x0250, fsd_ad, &[part_map_type1(0)]));
    disc.put_sector(35, build_td(35));
    disc.put_sector(256, build_avdp(256, 32, 4 * SECTOR as u32, 32, 4 * SECTOR as u32));
    disc.put_sector(u64::from(part_start), build_fsd(0, encode_long_ad(0, SECTOR as u32, 1, 0)));

    let root_fids = build_fid(1, 0x00, &encode_cs0_8("movie.m2ts"), encode_long_ad(0, SECTOR as u32, 2, 0));
    disc.put_sector(u64::from(part_start + 1), build_efe(1, 4, 3, root_fids.len() as u64, &root_fids));

    // 100 non-contiguous extents of 450,000 sectors each = 92,160,000,000 bytes (~85.8 GiB / 92.16 GB)
    let ext_sectors = 450_000u32;
    let ext_bytes = ext_sectors * SECTOR as u32; // 921,600,000 bytes (< 2^30)
    let num_extents = 100u32;
    let total_file_size = u64::from(ext_bytes) * u64::from(num_extents);
    assert!(total_file_size > 90_000_000_000);

    let mut fe_ads = Vec::new();
    let mut aed_ads = Vec::new();
    for i in 0..num_extents {
        // Leave a 10-sector gap between extents so they stay 100 distinct runs.
        let block = 100 + i * (ext_sectors + 10);
        let ad = encode_long_ad(0, ext_bytes, block, 0);
        if i < 50 {
            fe_ads.extend_from_slice(&ad);
        } else {
            aed_ads.extend_from_slice(&ad);
        }
    }
    fe_ads.extend_from_slice(&encode_long_ad(3, SECTOR as u32, 5, 0));

    disc.put_sector(u64::from(part_start + 2), build_efe(2, 5, 1, total_file_size, &fe_ads));
    disc.put_sector(u64::from(part_start + 5), build_aed(5, 2, &aed_ads));

    let read_count = Arc::clone(&disc.read_count);
    let mut fs = mrr_discfs::open(Box::new(disc)).expect("mount 90 GB virtual UHD");
    assert_eq!(fs.size("/movie.m2ts").unwrap(), total_file_size);
    assert_eq!(fs.extents("/movie.m2ts").unwrap().unwrap().len(), 100);

    let mut f = fs.open("/movie.m2ts").unwrap();
    *read_count.lock().unwrap() = 0;

    // Seek to extent 0, extent 50 (~46 GB), extent 99 (~92 GB), and verify exact synthesized bytes.
    for ext_idx in [0u64, 50, 99, 17] {
        let file_pos = ext_idx * u64::from(ext_bytes) + 12345;
        let expected_block = 100 + ext_idx * u64::from(ext_sectors + 10);
        let expected_lba = u64::from(part_start) + expected_block + (12345 / SECTOR as u64);
        let in_sector = 12345 % SECTOR;

        f.seek(SeekFrom::Start(file_pos)).unwrap();
        let mut buf = [0u8; 32];
        f.read_exact(&mut buf).unwrap();
        for (j, &b) in buf.iter().enumerate() {
            assert_eq!(b, VirtualHugeDisc::synth_byte(expected_lba, in_sector + j));
        }
    }

    assert_eq!(*read_count.lock().unwrap(), 4, "each random seek should do exactly 1 sector read");
}

// ---------------------------------------------------------------------------
// 4. ISO 9660 + Joliet + Multi-extent + UDF-over-ISO bridge preference
// ---------------------------------------------------------------------------

#[test]
fn iso9660_with_joliet_preferred_over_pvd() {
    let mut disc = MemDisc::new(100);

    // PVD at LBA 16 -> plain root at LBA 20
    disc.sector_mut(16)
        .copy_from_slice(&build_iso_vd(1, b"PLAIN_ISO", None, 20, SECTOR as u32));
    // Joliet Level 3 SVD at LBA 17 -> Joliet root at LBA 21
    let mut joliet_label = Vec::new();
    for u in "Joliet Disc 日本".encode_utf16() {
        joliet_label.extend_from_slice(&u.to_be_bytes());
    }
    disc.sector_mut(17)
        .copy_from_slice(&build_iso_vd(2, &joliet_label, Some(&[0x25, 0x2F, 0x45]), 21, SECTOR as u32));
    // Terminator at LBA 18
    disc.sector_mut(18).copy_from_slice(&build_iso_terminator());

    // Plain root (LBA 20) has short 8.3 name
    let mut plain_dir = Vec::new();
    plain_dir.extend(build_iso_dir_record(20, SECTOR as u32, 0x02, &[0x00]));
    plain_dir.extend(build_iso_dir_record(20, SECTOR as u32, 0x02, &[0x01]));
    plain_dir.extend(build_iso_dir_record(30, 12, 0x00, b"SHORT.TXT;1"));
    disc.write_bytes(20, &plain_dir);

    // Joliet root (LBA 21) has long Unicode names + subdirectory at LBA 22
    let encode_u16 = |s: &str| -> Vec<u8> {
        s.encode_utf16().flat_map(u16::to_be_bytes).collect()
    };
    let mut j_root = Vec::new();
    j_root.extend(build_iso_dir_record(21, SECTOR as u32, 0x02, &[0x00]));
    j_root.extend(build_iso_dir_record(21, SECTOR as u32, 0x02, &[0x01]));
    j_root.extend(build_iso_dir_record(30, 12, 0x00, &encode_u16("Long File Name — Café.txt;1")));
    j_root.extend(build_iso_dir_record(22, SECTOR as u32, 0x02, &encode_u16("Extras Folder")));
    disc.write_bytes(21, &j_root);

    // Joliet subdir (LBA 22) has a multi-extent file across LBA 35 (2048 B) and LBA 40 (500 B)
    let mut j_sub = Vec::new();
    j_sub.extend(build_iso_dir_record(22, SECTOR as u32, 0x02, &[0x00]));
    j_sub.extend(build_iso_dir_record(21, SECTOR as u32, 0x02, &[0x01]));
    let multi_name = encode_u16("Big Clip.mkv;1");
    j_sub.extend(build_iso_dir_record(35, SECTOR as u32, 0x80, &multi_name)); // multi-extent
    j_sub.extend(build_iso_dir_record(40, 500, 0x00, &multi_name)); // final extent
    disc.write_bytes(22, &j_sub);

    disc.write_bytes(30, b"hello joliet");
    let part1 = vec![0xAAu8; SECTOR];
    let part2 = vec![0x55u8; 500];
    disc.write_bytes(35, &part1);
    disc.write_bytes(40, &part2);

    let mut fs = mrr_discfs::open(Box::new(disc)).expect("mount Joliet ISO");
    assert_eq!(fs.kind(), FsKind::Joliet);
    assert_eq!(fs.udf_revision(), None);
    assert_eq!(fs.volume_label(), "Joliet Disc 日本");

    let root = fs.list("/").unwrap();
    let names: Vec<&str> = root.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec!["Extras Folder", "Long File Name — Café.txt"]);

    assert_eq!(fs.read("long file name — café.txt").unwrap(), b"hello joliet");
    assert_eq!(fs.size("/extras folder/big clip.mkv").unwrap(), SECTOR as u64 + 500);
    assert_eq!(
        fs.extents("/Extras Folder/Big Clip.mkv").unwrap(),
        Some(vec![
            Extent { lba: 35, bytes: SECTOR as u64 },
            Extent { lba: 40, bytes: 500 },
        ])
    );

    let mut expected_multi = part1;
    expected_multi.extend_from_slice(&part2);
    assert_eq!(fs.read("/Extras Folder/Big Clip.mkv").unwrap(), expected_multi);
}

#[test]
fn plain_iso9660_strips_version_and_trailing_dot_and_spans_sectors() {
    let mut disc = MemDisc::new(80);
    disc.sector_mut(16)
        .copy_from_slice(&build_iso_vd(1, b"PLAIN_CD", None, 20, 2 * SECTOR as u32));
    disc.sector_mut(17).copy_from_slice(&build_iso_terminator());

    // First sector of root dir (LBA 20)
    let mut sec0 = Vec::new();
    sec0.extend(build_iso_dir_record(20, 2 * SECTOR as u32, 0x02, &[0x00]));
    sec0.extend(build_iso_dir_record(20, 2 * SECTOR as u32, 0x02, &[0x01]));
    sec0.extend(build_iso_dir_record(30, 6, 0x00, b"README.;1"));
    disc.write_bytes(20, &sec0);

    // Second sector of root dir (LBA 21) after zero padding at end of LBA 20
    let sec1 = build_iso_dir_record(31, 4, 0x00, b"DATA.BIN;1");
    disc.write_bytes(21, &sec1);

    disc.write_bytes(30, b"readme");
    disc.write_bytes(31, b"1234");

    let mut fs = mrr_discfs::open(Box::new(disc)).expect("mount plain ISO 9660");
    assert_eq!(fs.kind(), FsKind::Iso9660);
    assert_eq!(fs.volume_label(), "PLAIN_CD");

    let root = fs.list("").unwrap();
    let names: Vec<&str> = root.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec!["DATA.BIN", "README"]);
    assert_eq!(fs.read("readme").unwrap(), b"readme");
    assert_eq!(fs.read("/data.bin").unwrap(), b"1234");
}

#[test]
fn bridge_disc_prefers_udf_over_iso9660() {
    let (mut disc, _) = build_udf_102_disc(false);
    // Also place a valid ISO 9660 PVD at LBA 16 + root dir at LBA 20.
    disc.sector_mut(16)
        .copy_from_slice(&build_iso_vd(1, b"ISO_SIDE", None, 20, SECTOR as u32));
    disc.sector_mut(17).copy_from_slice(&build_iso_terminator());
    let mut iso_root = Vec::new();
    iso_root.extend(build_iso_dir_record(20, SECTOR as u32, 0x02, &[0x00]));
    iso_root.extend(build_iso_dir_record(20, SECTOR as u32, 0x02, &[0x01]));
    disc.write_bytes(20, &iso_root);

    let fs = mrr_discfs::open(Box::new(disc)).expect("mount bridge disc");
    assert_eq!(fs.kind(), FsKind::Udf);
    assert_eq!(fs.volume_label(), "MY_DVD_102");
}

// ---------------------------------------------------------------------------
// 5. Truncated and corrupted images (must return Err, never panic or loop)
// ---------------------------------------------------------------------------

#[test]
fn truncated_and_empty_images_return_error() {
    assert!(mrr_discfs::open(Box::new(MemDisc::new(0))).is_err());
    assert!(mrr_discfs::open(Box::new(MemDisc::new(10))).is_err());
    assert!(mrr_discfs::open(Box::new(MemDisc::new(300))).is_err());

    // Valid AVDP at 256 pointing to VDS past EOF
    let mut disc = MemDisc::new(260);
    disc.sector_mut(256)
        .copy_from_slice(&build_avdp(256, 5000, 4 * SECTOR as u32, 6000, 4 * SECTOR as u32));
    assert!(mrr_discfs::open(Box::new(disc)).is_err());
}

#[test]
fn corrupted_udf_loops_and_overflows_do_not_panic_or_hang() {
    // 1. Self-looping VDP (Tag 3 pointing back to itself)
    {
        let mut disc = MemDisc::new(300);
        let mut vdp = [0u8; SECTOR];
        vdp[20..24].copy_from_slice(&(SECTOR as u32).to_le_bytes());
        vdp[24..28].copy_from_slice(&32u32.to_le_bytes());
        stamp_udf_tag(&mut vdp, 3, 32, 512 - 16);
        disc.sector_mut(32).copy_from_slice(&vdp);
        disc.sector_mut(256)
            .copy_from_slice(&build_avdp(256, 32, SECTOR as u32, 32, SECTOR as u32));
        assert!(matches!(mrr_discfs::open(Box::new(disc)), Err(Error::Malformed(_))));
    }

    // 2. Self-looping AED (Tag 258 pointing back to itself)
    {
        let (mut disc, _) = build_udf_102_disc(false);
        let loop_ad = encode_short_ad(3, SECTOR as u32, 20);
        disc.sector_mut(105)
            .copy_from_slice(&build_fe(5, 5, 0, 4096, &loop_ad));
        disc.sector_mut(120)
            .copy_from_slice(&build_aed(20, 5, &loop_ad));
        let mut fs = mrr_discfs::open(Box::new(disc)).unwrap();
        assert!(matches!(fs.open("VIDEO_TS/VIDEO_TS.IFO"), Err(Error::Malformed(_))));
    }

    // 3. Self-looping FSD (next_extent pointing back to itself)
    {
        let (mut disc, _) = build_udf_102_disc(false);
        let mut fsd = build_fsd(0, encode_long_ad(0, SECTOR as u32, 1, 0));
        fsd[448..464].copy_from_slice(&encode_long_ad(0, SECTOR as u32, 0, 0));
        stamp_udf_tag(&mut fsd, 256, 0, 512 - 16);
        disc.sector_mut(100).copy_from_slice(&fsd);
        assert!(matches!(mrr_discfs::open(Box::new(disc)), Err(Error::Malformed(_))));
    }

    // 4. Outrageous l_ea/l_ad and inline info_len > l_ad
    {
        let (mut disc, _) = build_udf_102_disc(false);
        let mut bad_fe = [0u8; SECTOR];
        bad_fe[27] = 5;
        bad_fe[34..36].copy_from_slice(&3u16.to_le_bytes()); // inline
        bad_fe[56..64].copy_from_slice(&1_000_000u64.to_le_bytes()); // > l_ad
        bad_fe[172..176].copy_from_slice(&10u32.to_le_bytes());
        stamp_udf_tag(&mut bad_fe, 261, 2, 176 + 10 - 16);
        disc.sector_mut(102).copy_from_slice(&bad_fe);
        let mut fs = mrr_discfs::open(Box::new(disc)).unwrap();
        assert!(matches!(fs.open("/embedded.txt"), Err(Error::Malformed(_))));
    }

    // 5. Outrageous directory size (500 GiB) must fail cleanly without OOM
    {
        let (mut disc, _) = build_udf_102_disc(false);
        let ad = encode_short_ad(0, SECTOR as u32, 4);
        disc.sector_mut(103)
            .copy_from_slice(&build_fe(3, 4, 0, 500 * 1024 * 1024 * 1024, &ad));
        let mut fs = mrr_discfs::open(Box::new(disc)).unwrap();
        assert!(matches!(fs.list("/VIDEO_TS"), Err(Error::Malformed(_))));
    }

    // 6. Corrupt descriptor CRC on a file FE
    {
        let (mut disc, _) = build_udf_102_disc(false);
        disc.sector_mut(105)[100] ^= 0xFF; // flip byte without updating CRC
        let mut fs = mrr_discfs::open(Box::new(disc)).unwrap();
        assert!(matches!(fs.size("/VIDEO_TS/VIDEO_TS.IFO"), Err(Error::Malformed(_))));
    }

    // 7. Path traversal `..` rejected
    {
        let (disc, _) = build_udf_102_disc(false);
        let mut fs = mrr_discfs::open(Box::new(disc)).unwrap();
        assert!(matches!(fs.open("/VIDEO_TS/../embedded.txt"), Err(Error::NotFound(_))));
        assert!(matches!(fs.size("/VIDEO_TS"), Err(Error::NotFound(_))));
        assert!(matches!(fs.list("/embedded.txt"), Err(Error::NotFound(_))));
    }
}

#[test]
fn corrupted_iso9660_returns_errors_without_panicking() {
    // 1. Directory record length < 34
    {
        let mut disc = MemDisc::new(40);
        disc.sector_mut(16)
            .copy_from_slice(&build_iso_vd(1, b"BAD_REC", None, 20, SECTOR as u32));
        disc.sector_mut(17).copy_from_slice(&build_iso_terminator());
        disc.sector_mut(20)[0] = 10; // invalid < 34
        let mut fs = mrr_discfs::open(Box::new(disc)).unwrap();
        assert!(matches!(fs.list("/"), Err(Error::Malformed(_))));
    }

    // 2. Unterminated multi-extent record
    {
        let mut disc = MemDisc::new(40);
        disc.sector_mut(16)
            .copy_from_slice(&build_iso_vd(1, b"BAD_MULTI", None, 20, SECTOR as u32));
        disc.sector_mut(17).copy_from_slice(&build_iso_terminator());
        let rec = build_iso_dir_record(30, SECTOR as u32, 0x80, b"BROKEN.BIN;1");
        disc.write_bytes(20, &rec);
        let mut fs = mrr_discfs::open(Box::new(disc)).unwrap();
        assert!(matches!(fs.list("/"), Err(Error::Malformed(_))));
    }

    // 3. Root directory pointing past EOF
    {
        let mut disc = MemDisc::new(30);
        disc.sector_mut(16)
            .copy_from_slice(&build_iso_vd(1, b"TRUNC_ISO", None, 9999, SECTOR as u32));
        disc.sector_mut(17).copy_from_slice(&build_iso_terminator());
        let mut fs = mrr_discfs::open(Box::new(disc)).unwrap();
        assert!(matches!(fs.list("/"), Err(Error::Malformed(_))));
    }

    // 4. Odd Joliet file identifier length
    {
        let mut disc = MemDisc::new(40);
        disc.sector_mut(16)
            .copy_from_slice(&build_iso_vd(2, b"\x00J", Some(&[0x25, 0x2F, 0x45]), 20, SECTOR as u32));
        disc.sector_mut(17).copy_from_slice(&build_iso_terminator());
        let bad_rec = build_iso_dir_record(30, 10, 0x00, &[0x00, b'A', 0x00]); // 3 bytes (odd!)
        disc.write_bytes(20, &bad_rec);
        let mut fs = mrr_discfs::open(Box::new(disc)).unwrap();
        assert!(matches!(fs.list("/"), Err(Error::Malformed(_))));
    }
}
