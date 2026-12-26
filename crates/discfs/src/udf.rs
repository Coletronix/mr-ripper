//! UDF 1.02–2.60 (ECMA-167 / OSTA UDF) file system reader.

use crate::iso9660::name_eq_ignore_case;
use crate::stream::{ExtentReader, FileRun, InlineReader, finalize_runs, runs_to_extents};
use mrr_core::{DirEntry, Error, Extent, ReadSeek, Result, SECTOR, SectorReader};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

const TAG_PVD: u16 = 1;
const TAG_AVDP: u16 = 2;
const TAG_VDP: u16 = 3;
const TAG_PD: u16 = 5;
const TAG_LVD: u16 = 6;
const TAG_TD: u16 = 8;
const TAG_FSD: u16 = 256;
const TAG_FID: u16 = 257;
const TAG_AED: u16 = 258;
const TAG_FE: u16 = 261;
const TAG_EFE: u16 = 266;

const FILE_TYPE_DIR: u8 = 4;
const FILE_TYPE_META: u8 = 250;
const FILE_TYPE_META_MIRROR: u8 = 251;

const FID_DIR: u8 = 0x02;
const FID_DELETED: u8 = 0x04;
const FID_PARENT: u8 = 0x08;

const MAX_VDS_SECTORS: usize = 1024;
const MAX_VDP_HOPS: usize = 64;
const MAX_FSD_HOPS: usize = 64;
const MAX_AED_HOPS: usize = 4096;
const MAX_AED_BYTES: usize = 16 * 1024 * 1024;
const MAX_DIR_BYTES: usize = 64 * 1024 * 1024;
const MAX_BLOCK_SIZE: usize = 65536;

/// Result of attempting to mount UDF, distinguishing "not UDF at all" from "found UDF anchor,
/// but UDF structures are damaged".
pub(crate) enum UdfMountError {
    NotUdf,
    Corrupt(Error),
}

#[derive(Clone, Copy, Debug)]
struct ExtentAd {
    len: u32,
    loc: u32,
}

#[derive(Clone, Copy, Debug)]
struct LongAd {
    len_and_type: u32,
    block: u32,
    part_ref: u16,
}

impl LongAd {
    fn len(self) -> u32 {
        self.len_and_type & 0x3FFF_FFFF
    }
    fn extent_type(self) -> u8 {
        (self.len_and_type >> 30) as u8
    }
}

#[derive(Clone, Debug)]
struct PartitionDesc {
    vds_num: u32,
    start_sector: u64,
    length_sectors: u64,
}

#[derive(Clone, Debug)]
enum PartitionMapSpec {
    Physical {
        part_num: u16,
    },
    Metadata {
        part_num: u16,
        meta_file_loc: u32,
        mirror_file_loc: u32,
    },
}

#[derive(Clone, Debug)]
enum Partition {
    Physical {
        start_sector: u64,
        length_sectors: u64,
    },
    Metadata {
        phys_start_sector: u64,
        phys_length_sectors: u64,
        meta_file_loc: u32,
        mirror_file_loc: u32,
        primary_runs: Option<Vec<FileRun>>,
        mirror_runs: Option<Vec<FileRun>>,
        mirror_tried: bool,
        use_mirror: bool,
    },
}

#[derive(Clone, Debug)]
enum EntryData {
    Inline(Vec<u8>),
    Extents(Vec<FileRun>),
}

#[derive(Clone, Debug)]
struct ParsedEntry {
    file_type: u8,
    size: u64,
    data: EntryData,
}

#[derive(Clone, Debug)]
struct FidEntry {
    name: String,
    is_dir_hint: bool,
    icb: LongAd,
}

pub(crate) struct UdfFs {
    reader: Arc<Mutex<Box<dyn SectorReader>>>,
    volume_label: String,
    revision: u16,
    block_size: usize,
    sectors_per_block: u64,
    partitions: Vec<Partition>,
    root_icb: LongAd,
}

impl UdfFs {
    pub(crate) fn mount(reader: Arc<Mutex<Box<dyn SectorReader>>>) -> std::result::Result<Self, UdfMountError> {
        let total_sectors = {
            let guard = reader
                .lock()
                .map_err(|_| UdfMountError::Corrupt(Error::other("sector reader lock poisoned")))?;
            guard.sector_count()
        };
        if total_sectors == 0 {
            return Err(UdfMountError::NotUdf);
        }

        // Check standard AVDP locations: 256, N-256, N-257 (when N = sector_count - 1), and N.
        let mut candidates = Vec::with_capacity(4);
        for candidate in [
            Some(256u64),
            total_sectors.checked_sub(256),
            total_sectors.checked_sub(257),
            total_sectors.checked_sub(1),
        ]
        .into_iter()
        .flatten()
        {
            if candidate < total_sectors && !candidates.contains(&candidate) {
                candidates.push(candidate);
            }
        }

        let mut found_anchor = false;
        let mut last_err: Option<Error> = None;

        for lba in candidates {
            let mut sector = [0u8; SECTOR];
            if read_physical_sector(&reader, lba, &mut sector).is_err() {
                continue;
            }
            let Ok(tag) = parse_tag(&sector) else {
                continue;
            };
            if tag.id != TAG_AVDP {
                continue;
            }
            if lba <= u64::from(u32::MAX) && tag.location != lba as u32 {
                continue;
            }
            found_anchor = true;

            let main_vds = parse_extent_ad(&sector[16..24]);
            let reserve_vds = parse_extent_ad(&sector[24..32]);

            match Self::mount_from_avdp(Arc::clone(&reader), main_vds, reserve_vds) {
                Ok(fs) => return Ok(fs),
                Err(err) => {
                    log::debug!("UDF mount failed for AVDP at LBA {lba}: {err}");
                    last_err = Some(err);
                }
            }
        }

        if found_anchor {
            Err(UdfMountError::Corrupt(
                last_err.unwrap_or_else(|| Error::malformed("UDF anchor found but volume descriptors are unusable")),
            ))
        } else {
            Err(UdfMountError::NotUdf)
        }
    }

    fn mount_from_avdp(
        reader: Arc<Mutex<Box<dyn SectorReader>>>,
        main_vds: ExtentAd,
        reserve_vds: ExtentAd,
    ) -> Result<Self> {
        let mut last_err = None;
        for (label, vds_ext) in [("main", main_vds), ("reserve", reserve_vds)] {
            if vds_ext.len < SECTOR as u32 {
                continue;
            }
            match Self::mount_from_vds(Arc::clone(&reader), vds_ext) {
                Ok(fs) => return Ok(fs),
                Err(err) => {
                    log::debug!("UDF {label} VDS at LBA {} failed: {err}", vds_ext.loc);
                    last_err = Some(err);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| Error::malformed("neither main nor reserve UDF VDS is valid")))
    }

    fn mount_from_vds(reader: Arc<Mutex<Box<dyn SectorReader>>>, vds_ext: ExtentAd) -> Result<Self> {
        let vds = parse_vds(&reader, vds_ext)?;

        let block_size = vds.block_size as usize;
        if block_size < SECTOR || !block_size.is_multiple_of(SECTOR) || block_size > MAX_BLOCK_SIZE {
            return Err(Error::malformed(format!(
                "unsupported UDF logical block size {block_size}"
            )));
        }
        let sectors_per_block = (block_size / SECTOR) as u64;

        let mut partitions = Vec::with_capacity(vds.part_maps.len());
        for map in vds.part_maps {
            match map {
                PartitionMapSpec::Physical { part_num } => {
                    let pd = vds.partitions.get(&part_num).ok_or_else(|| {
                        Error::malformed(format!("UDF partition map references missing partition {part_num}"))
                    })?;
                    partitions.push(Partition::Physical {
                        start_sector: pd.start_sector,
                        length_sectors: pd.length_sectors,
                    });
                }
                PartitionMapSpec::Metadata { part_num, meta_file_loc, mirror_file_loc } => {
                    let pd = vds.partitions.get(&part_num).ok_or_else(|| {
                        Error::malformed(format!(
                            "UDF metadata partition map references missing physical partition {part_num}"
                        ))
                    })?;
                    partitions.push(Partition::Metadata {
                        phys_start_sector: pd.start_sector,
                        phys_length_sectors: pd.length_sectors,
                        meta_file_loc,
                        mirror_file_loc,
                        primary_runs: None,
                        mirror_runs: None,
                        mirror_tried: false,
                        use_mirror: false,
                    });
                }
            }
        }

        let volume_label = if !vds.logical_volume_id.is_empty() {
            vds.logical_volume_id
        } else {
            vds.pvd_volume_id.unwrap_or_default()
        };

        let mut fs = Self {
            reader,
            volume_label,
            revision: vds.revision,
            block_size,
            sectors_per_block,
            partitions,
            root_icb: LongAd { len_and_type: 0, block: 0, part_ref: 0 },
        };

        // Load metadata partition maps (falling back to mirror if primary fails).
        for idx in 0..fs.partitions.len() {
            if matches!(fs.partitions[idx], Partition::Metadata { .. }) {
                fs.init_metadata_partition(idx)?;
            }
        }

        // Follow File Set Descriptor(s) to find the root directory ICB.
        fs.root_icb = fs.read_root_icb(vds.fsd_ad)?;

        // Verify the root directory ICB is readable and actually a directory.
        let root_entry = fs.read_entry(fs.root_icb)?;
        if root_entry.file_type != FILE_TYPE_DIR {
            return Err(Error::malformed(format!(
                "UDF root ICB is not a directory (file type {})",
                root_entry.file_type
            )));
        }

        Ok(fs)
    }

    pub(crate) fn revision(&self) -> u16 {
        self.revision
    }

    pub(crate) fn volume_label(&self) -> String {
        self.volume_label.clone()
    }

    pub(crate) fn list(&mut self, dir: &str) -> Result<Vec<DirEntry>> {
        let (icb, entry) = self.resolve(dir)?;
        if entry.file_type != FILE_TYPE_DIR {
            return Err(Error::NotFound(dir.to_owned()));
        }
        let fids = self.read_dir_fids_with_fallback(icb, &entry)?;
        let mut entries = Vec::with_capacity(fids.len());
        for fid in fids {
            let child = self.read_entry(fid.icb)?;
            let is_dir = child.file_type == FILE_TYPE_DIR;
            entries.push(DirEntry {
                name: fid.name,
                is_dir,
                size: if is_dir { 0 } else { child.size },
            });
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(entries)
    }

    pub(crate) fn size(&mut self, path: &str) -> Result<u64> {
        let (_, entry) = self.resolve(path)?;
        if entry.file_type == FILE_TYPE_DIR {
            return Err(Error::NotFound(path.to_owned()));
        }
        Ok(entry.size)
    }

    pub(crate) fn open(&mut self, path: &str) -> Result<Box<dyn ReadSeek>> {
        let (_, entry) = self.resolve(path)?;
        if entry.file_type == FILE_TYPE_DIR {
            return Err(Error::NotFound(path.to_owned()));
        }
        match entry.data {
            EntryData::Inline(bytes) => Ok(Box::new(InlineReader::new(bytes))),
            EntryData::Extents(runs) => Ok(Box::new(ExtentReader::new(
                Arc::clone(&self.reader),
                runs,
                entry.size,
            ))),
        }
    }

    pub(crate) fn extents(&mut self, path: &str) -> Result<Option<Vec<Extent>>> {
        let (_, entry) = self.resolve(path)?;
        if entry.file_type == FILE_TYPE_DIR {
            return Err(Error::NotFound(path.to_owned()));
        }
        match entry.data {
            EntryData::Inline(_) => Ok(Some(Vec::new())),
            EntryData::Extents(runs) => Ok(Some(runs_to_extents(&runs))),
        }
    }

    fn resolve(&mut self, path: &str) -> Result<(LongAd, ParsedEntry)> {
        let mut cur_icb = self.root_icb;
        let mut current = self.read_entry(cur_icb)?;
        for part in path.split('/').filter(|p| !p.is_empty() && *p != ".") {
            if part == ".." {
                return Err(Error::NotFound(path.to_owned()));
            }
            if current.file_type != FILE_TYPE_DIR {
                return Err(Error::NotFound(path.to_owned()));
            }
            let fids = self.read_dir_fids_with_fallback(cur_icb, &current)?;
            let matched = fids
                .iter()
                .find(|f| f.name == part)
                .or_else(|| fids.iter().find(|f| name_eq_ignore_case(&f.name, part)))
                .ok_or_else(|| Error::NotFound(path.to_owned()))?;
            cur_icb = matched.icb;
            current = self.read_entry(cur_icb)?;
        }
        Ok((cur_icb, current))
    }

    fn read_dir_fids_with_fallback(&mut self, icb: LongAd, dir: &ParsedEntry) -> Result<Vec<FidEntry>> {
        match self.read_dir_fids(dir) {
            Ok(fids) => Ok(fids),
            Err(err) => {
                if self.try_switch_to_mirror(icb.part_ref as usize) {
                    let refreshed = self.read_entry(icb)?;
                    self.read_dir_fids(&refreshed)
                } else {
                    Err(err)
                }
            }
        }
    }

    fn init_metadata_partition(&mut self, part_ref: usize) -> Result<()> {
        let (phys_start, phys_len, meta_loc, mirror_loc) = match self.partitions[part_ref] {
            Partition::Metadata {
                phys_start_sector,
                phys_length_sectors,
                meta_file_loc,
                mirror_file_loc,
                ..
            } => (phys_start_sector, phys_length_sectors, meta_file_loc, mirror_file_loc),
            Partition::Physical { .. } => return Ok(()),
        };

        let primary_res = self.load_metadata_file_runs(phys_start, phys_len, meta_loc, FILE_TYPE_META);
        match primary_res {
            Ok(runs) => {
                if let Partition::Metadata { primary_runs, .. } = &mut self.partitions[part_ref] {
                    *primary_runs = Some(runs);
                }
                Ok(())
            }
            Err(primary_err) => {
                log::warn!(
                    "UDF primary metadata file at block {meta_loc} unreadable ({primary_err}); trying mirror at {mirror_loc}"
                );
                if mirror_loc == u32::MAX {
                    return Err(primary_err);
                }
                let mirror_runs = self.load_metadata_file_runs(
                    phys_start,
                    phys_len,
                    mirror_loc,
                    FILE_TYPE_META_MIRROR,
                )?;
                if let Partition::Metadata {
                    mirror_runs: slot,
                    mirror_tried,
                    use_mirror,
                    ..
                } = &mut self.partitions[part_ref]
                {
                    *slot = Some(mirror_runs);
                    *mirror_tried = true;
                    *use_mirror = true;
                }
                Ok(())
            }
        }
    }

    /// Lazily load and activate the metadata mirror for `part_ref` when the primary metadata data
    /// itself has an unreadable or corrupt block.
    fn try_switch_to_mirror(&mut self, part_ref: usize) -> bool {
        let Some(Partition::Metadata {
            phys_start_sector,
            phys_length_sectors,
            mirror_file_loc,
            mirror_tried,
            use_mirror,
            ..
        }) = self.partitions.get(part_ref).copied_meta_info()
        else {
            return false;
        };

        if use_mirror || mirror_tried || mirror_file_loc == u32::MAX {
            return false;
        }

        if let Partition::Metadata { mirror_tried: tried, .. } = &mut self.partitions[part_ref] {
            *tried = true;
        }

        match self.load_metadata_file_runs(
            phys_start_sector,
            phys_length_sectors,
            mirror_file_loc,
            FILE_TYPE_META_MIRROR,
        ) {
            Ok(runs) => {
                log::warn!("Switching UDF metadata partition {part_ref} to mirror at block {mirror_file_loc}");
                if let Partition::Metadata {
                    mirror_runs,
                    use_mirror: active,
                    ..
                } = &mut self.partitions[part_ref]
                {
                    *mirror_runs = Some(runs);
                    *active = true;
                }
                true
            }
            Err(err) => {
                log::debug!("UDF metadata mirror at block {mirror_file_loc} also failed: {err}");
                false
            }
        }
    }

    fn load_metadata_file_runs(
        &self,
        phys_start: u64,
        phys_len: u64,
        file_block: u32,
        expected_type: u8,
    ) -> Result<Vec<FileRun>> {
        let lba = phys_block_to_lba(phys_start, phys_len, file_block, self.sectors_per_block)?;
        let mut buf = vec![0u8; self.block_size];
        read_physical_bytes(&self.reader, lba, &mut buf)?;

        let tag = parse_tag(&buf)?;
        if tag.id != TAG_FE && tag.id != TAG_EFE {
            return Err(Error::malformed(format!(
                "UDF metadata file descriptor at LBA {lba} has unexpected tag {}",
                tag.id
            )));
        }

        let header_len = if tag.id == TAG_FE { 176usize } else { 216usize };
        if buf.len() < header_len {
            return Err(Error::malformed("UDF metadata FE/EFE truncated"));
        }
        let file_type = buf[27];
        if file_type != expected_type && file_type != FILE_TYPE_META && file_type != FILE_TYPE_META_MIRROR {
            return Err(Error::malformed(format!(
                "UDF metadata file has unexpected file type {file_type}"
            )));
        }
        let icb_flags = le_u16(&buf[34..36]);
        let ad_kind = (icb_flags & 0x0007) as u8;
        let info_len = le_u64(&buf[56..64]);
        let l_ea = le_u32(&buf[header_len - 8..header_len - 4]) as usize;
        let l_ad = le_u32(&buf[header_len - 4..header_len]) as usize;

        let ad_start = header_len
            .checked_add(l_ea)
            .ok_or_else(|| Error::malformed("UDF metadata FE l_ea overflow"))?;
        let ad_end = ad_start
            .checked_add(l_ad)
            .ok_or_else(|| Error::malformed("UDF metadata FE l_ad overflow"))?;
        if ad_end > buf.len() {
            return Err(Error::malformed("UDF metadata FE allocation descriptors exceed block"));
        }

        if ad_kind == 3 {
            return Err(Error::malformed("UDF metadata file cannot use inline data"));
        }

        // Parse allocation descriptors directly relative to this physical partition.
        let mut raw_runs: Vec<(Option<u64>, u64)> = Vec::new();
        let mut cur_ad_bytes = buf[ad_start..ad_end].to_vec();
        let mut visited: HashSet<u32> = HashSet::new();
        let mut hops = 0usize;

        'chain: loop {
            let mut off = 0usize;
            let stride = ad_stride(ad_kind)?;
            while off + stride <= cur_ad_bytes.len() {
                let (ext_type, ext_len, next_block, opt_part_ref) =
                    parse_single_ad(&cur_ad_bytes[off..off + stride], ad_kind)?;
                off += stride;

                if ext_type == 3 {
                    if ext_len < 24 || ext_len as usize > MAX_AED_BYTES {
                        return Err(Error::malformed("invalid UDF metadata AED length"));
                    }
                    hops += 1;
                    if hops > MAX_AED_HOPS || !visited.insert(next_block) {
                        return Err(Error::malformed("UDF metadata AED loop detected"));
                    }
                    let aed_lba = phys_block_to_lba(phys_start, phys_len, next_block, self.sectors_per_block)?;
                    let read_len = (ext_len as usize).div_ceil(self.block_size) * self.block_size;
                    let mut aed_buf = vec![0u8; read_len];
                    read_physical_bytes(&self.reader, aed_lba, &mut aed_buf)?;
                    let aed_tag = parse_tag(&aed_buf)?;
                    if aed_tag.id != TAG_AED {
                        return Err(Error::malformed(format!(
                            "expected AED tag 258 in metadata file, got {}",
                            aed_tag.id
                        )));
                    }
                    let aed_l_ad = le_u32(&aed_buf[20..24]) as usize;
                    let aed_end = 24usize
                        .checked_add(aed_l_ad)
                        .ok_or_else(|| Error::malformed("AED l_ad overflow"))?;
                    if aed_end > (ext_len as usize).min(aed_buf.len()) {
                        return Err(Error::malformed("AED l_ad exceeds extent length"));
                    }
                    cur_ad_bytes = aed_buf[24..aed_end].to_vec();
                    continue 'chain;
                }

                if ext_len == 0 {
                    continue;
                }
                if ext_type == 0 {
                    let run_lba = match opt_part_ref {
                        None => phys_block_to_lba(phys_start, phys_len, next_block, self.sectors_per_block)?,
                        Some(pref) => self.resolve_physical_only_lba(pref, next_block)?,
                    };
                    raw_runs.push((Some(run_lba), u64::from(ext_len)));
                } else {
                    raw_runs.push((None, u64::from(ext_len)));
                }
            }
            break;
        }

        let runs = finalize_runs(raw_runs, info_len);
        if runs.is_empty() {
            return Err(Error::malformed("UDF metadata file has no extents"));
        }
        Ok(runs)
    }

    fn resolve_physical_only_lba(&self, part_ref: u16, block: u32) -> Result<u64> {
        match self.partitions.get(part_ref as usize) {
            Some(Partition::Physical { start_sector, length_sectors }) => {
                phys_block_to_lba(*start_sector, *length_sectors, block, self.sectors_per_block)
            }
            Some(Partition::Metadata { .. }) => {
                Err(Error::malformed("self-referential UDF metadata partition"))
            }
            None => Err(Error::malformed(format!(
                "invalid UDF partition reference {part_ref}"
            ))),
        }
    }

    fn read_root_icb(&mut self, mut fsd_ad: LongAd) -> Result<LongAd> {
        let mut visited: HashSet<(u16, u32)> = HashSet::new();
        let mut best: Option<(u32, LongAd)> = None;

        for _ in 0..MAX_FSD_HOPS {
            if fsd_ad.len() < 480 || fsd_ad.extent_type() != 0 {
                break;
            }
            if !visited.insert((fsd_ad.part_ref, fsd_ad.block)) {
                return Err(Error::malformed("UDF File Set Descriptor chain loop"));
            }

            let buf = self.read_partition_descriptor(fsd_ad.part_ref, fsd_ad.block, self.block_size, |b| {
                let tag = parse_tag(b)?;
                if tag.id != TAG_FSD {
                    return Err(Error::malformed(format!(
                        "expected UDF File Set Descriptor (256), got tag {}",
                        tag.id
                    )));
                }
                Ok(())
            })?;

            if buf.len() < 464 {
                return Err(Error::malformed("UDF File Set Descriptor truncated"));
            }
            let fsd_num = le_u32(&buf[44..48]);
            let root_icb = parse_long_ad(&buf[400..416]);
            if best.is_none_or(|(prev, _)| fsd_num >= prev) {
                best = Some((fsd_num, root_icb));
            }
            fsd_ad = parse_long_ad(&buf[448..464]);
        }

        best.map(|(_, icb)| icb)
            .ok_or_else(|| Error::malformed("UDF File Set Descriptor not found"))
    }

    /// Read bytes from `(part_ref, block)` and validate with `check`. If `part_ref` is a Metadata
    /// Partition and reading or validation fails on the primary copy, transparently fall back to
    /// the Metadata Mirror File and retry once.
    fn read_partition_descriptor<F>(
        &mut self,
        part_ref: u16,
        block: u32,
        byte_len: usize,
        check: F,
    ) -> Result<Vec<u8>>
    where
        F: Fn(&[u8]) -> Result<()>,
    {
        let attempt = self
            .read_partition_bytes_raw(part_ref, block, byte_len)
            .and_then(|buf| {
                check(&buf)?;
                Ok(buf)
            });

        match attempt {
            Ok(buf) => Ok(buf),
            Err(err) => {
                if self.try_switch_to_mirror(part_ref as usize) {
                    let buf = self.read_partition_bytes_raw(part_ref, block, byte_len)?;
                    check(&buf)?;
                    Ok(buf)
                } else {
                    Err(err)
                }
            }
        }
    }

    fn read_partition_bytes_raw(&self, part_ref: u16, block: u32, byte_len: usize) -> Result<Vec<u8>> {
        let read_len = byte_len.div_ceil(SECTOR) * SECTOR;
        let runs = self.translate_extent(part_ref, block, read_len as u64)?;
        let mut out = vec![0u8; read_len];
        for run in runs {
            let dst_start = run.file_offset as usize;
            let dst_len = (run.len as usize).min(read_len.saturating_sub(dst_start));
            if dst_len == 0 {
                continue;
            }
            if let Some(lba) = run.lba {
                let sector_bytes = dst_len.div_ceil(SECTOR) * SECTOR;
                if sector_bytes == dst_len {
                    read_physical_bytes(&self.reader, lba, &mut out[dst_start..dst_start + dst_len])?;
                } else {
                    let mut tmp = vec![0u8; sector_bytes];
                    read_physical_bytes(&self.reader, lba, &mut tmp)?;
                    out[dst_start..dst_start + dst_len].copy_from_slice(&tmp[..dst_len]);
                }
            }
        }
        out.truncate(byte_len);
        Ok(out)
    }

    /// Translate an allocated byte range `(part_ref, block, byte_len)` into physical `FileRun`s.
    fn translate_extent(&self, part_ref: u16, block: u32, byte_len: u64) -> Result<Vec<FileRun>> {
        let part = self
            .partitions
            .get(part_ref as usize)
            .ok_or_else(|| Error::malformed(format!("invalid UDF partition reference {part_ref}")))?;

        match part {
            Partition::Physical { start_sector, length_sectors } => {
                let lba = phys_block_to_lba(*start_sector, *length_sectors, block, self.sectors_per_block)?;
                Ok(finalize_runs([(Some(lba), byte_len)], byte_len))
            }
            Partition::Metadata {
                primary_runs,
                mirror_runs,
                use_mirror,
                ..
            } => {
                let meta_runs = if *use_mirror {
                    mirror_runs.as_deref()
                } else {
                    primary_runs.as_deref()
                }
                .ok_or_else(|| Error::malformed("UDF metadata partition has no loaded extent map"))?;

                let meta_start = u64::from(block)
                    .checked_mul(self.block_size as u64)
                    .ok_or_else(|| Error::malformed("UDF metadata block offset overflow"))?;
                let meta_end = meta_start
                    .checked_add(byte_len)
                    .ok_or_else(|| Error::malformed("UDF metadata extent end overflow"))?;

                let mut translated: Vec<(Option<u64>, u64)> = Vec::new();
                let mut cursor = meta_start;

                // Binary search to first metadata run overlapping `meta_start`.
                let mut idx = meta_runs
                    .partition_point(|r| r.file_offset <= cursor)
                    .saturating_sub(1);

                while cursor < meta_end {
                    let Some(mrun) = meta_runs.get(idx) else {
                        return Err(Error::malformed(format!(
                            "UDF metadata partition block {block} (offset {cursor}) out of range"
                        )));
                    };
                    let mrun_end = mrun.file_offset + mrun.len;
                    if cursor >= mrun_end {
                        idx += 1;
                        continue;
                    }
                    if cursor < mrun.file_offset {
                        return Err(Error::malformed("UDF metadata partition has gap in extent map"));
                    }
                    let take = (mrun_end - cursor).min(meta_end - cursor);
                    let in_run = cursor - mrun.file_offset;
                    if !in_run.is_multiple_of(SECTOR as u64) {
                        return Err(Error::malformed("unaligned UDF metadata partition mapping"));
                    }
                    let mapped_lba = match mrun.lba {
                        Some(base) => Some(
                            base.checked_add(in_run / SECTOR as u64)
                                .ok_or_else(|| Error::malformed("UDF metadata LBA overflow"))?,
                        ),
                        None => None,
                    };
                    translated.push((mapped_lba, take));
                    cursor += take;
                    if cursor >= mrun_end {
                        idx += 1;
                    }
                }

                Ok(finalize_runs(translated, byte_len))
            }
        }
    }

    fn read_entry(&mut self, icb: LongAd) -> Result<ParsedEntry> {
        let buf = self.read_partition_descriptor(icb.part_ref, icb.block, self.block_size, |b| {
            let tag = parse_tag(b)?;
            if tag.id != TAG_FE && tag.id != TAG_EFE {
                return Err(Error::malformed(format!(
                    "expected UDF FE (261) or EFE (266), got tag {}",
                    tag.id
                )));
            }
            Ok(())
        })?;

        let tag = parse_tag(&buf)?;
        let header_len = if tag.id == TAG_FE { 176usize } else { 216usize };
        if buf.len() < header_len {
            return Err(Error::malformed("UDF FE/EFE truncated"));
        }

        let file_type = buf[27];
        let icb_flags = le_u16(&buf[34..36]);
        let ad_kind = (icb_flags & 0x0007) as u8;
        let info_len = le_u64(&buf[56..64]);
        let l_ea = le_u32(&buf[header_len - 8..header_len - 4]) as usize;
        let l_ad = le_u32(&buf[header_len - 4..header_len]) as usize;

        let ad_start = header_len
            .checked_add(l_ea)
            .ok_or_else(|| Error::malformed("UDF FE l_ea overflow"))?;
        let ad_end = ad_start
            .checked_add(l_ad)
            .ok_or_else(|| Error::malformed("UDF FE l_ad overflow"))?;
        if ad_end > buf.len() {
            return Err(Error::malformed("UDF FE allocation descriptors exceed block size"));
        }

        if ad_kind == 3 {
            if info_len > l_ad as u64 {
                return Err(Error::malformed(format!(
                    "UDF inline file length {info_len} exceeds embedded AD length {l_ad}"
                )));
            }
            let data = buf[ad_start..ad_start + info_len as usize].to_vec();
            return Ok(ParsedEntry {
                file_type,
                size: info_len,
                data: EntryData::Inline(data),
            });
        }

        let runs = self.collect_entry_runs(icb.part_ref, ad_kind, &buf[ad_start..ad_end], info_len)?;
        Ok(ParsedEntry {
            file_type,
            size: info_len,
            data: EntryData::Extents(runs),
        })
    }

    fn collect_entry_runs(
        &mut self,
        initial_part_ref: u16,
        ad_kind: u8,
        initial_ads: &[u8],
        info_len: u64,
    ) -> Result<Vec<FileRun>> {
        let stride = ad_stride(ad_kind)?;
        let mut raw_runs: Vec<(Option<u64>, u64)> = Vec::new();
        let mut cur_part_ref = initial_part_ref;
        let mut cur_ads = initial_ads.to_vec();
        let mut visited: HashSet<(u16, u32)> = HashSet::new();
        let mut hops = 0usize;

        'chain: loop {
            let mut off = 0usize;
            while off + stride <= cur_ads.len() {
                let (ext_type, ext_len, block, opt_part_ref) =
                    parse_single_ad(&cur_ads[off..off + stride], ad_kind)?;
                off += stride;

                let target_part = opt_part_ref.unwrap_or(cur_part_ref);

                if ext_type == 3 {
                    if ext_len < 24 || ext_len as usize > MAX_AED_BYTES {
                        return Err(Error::malformed(format!(
                            "invalid UDF AED continuation extent length {ext_len}"
                        )));
                    }
                    hops += 1;
                    if hops > MAX_AED_HOPS || !visited.insert((target_part, block)) {
                        return Err(Error::malformed("UDF AED continuation loop detected"));
                    }
                    let read_len = (ext_len as usize).div_ceil(self.block_size) * self.block_size;
                    let aed_buf = self.read_partition_descriptor(target_part, block, read_len, |b| {
                        let tag = parse_tag(b)?;
                        if tag.id != TAG_AED {
                            return Err(Error::malformed(format!(
                                "expected UDF AED (258), got tag {}",
                                tag.id
                            )));
                        }
                        Ok(())
                    })?;
                    let aed_l_ad = le_u32(&aed_buf[20..24]) as usize;
                    let aed_end = 24usize
                        .checked_add(aed_l_ad)
                        .ok_or_else(|| Error::malformed("UDF AED l_ad overflow"))?;
                    if aed_end > (ext_len as usize).min(aed_buf.len()) {
                        return Err(Error::malformed("UDF AED l_ad exceeds continuation extent"));
                    }
                    cur_part_ref = target_part;
                    cur_ads = aed_buf[24..aed_end].to_vec();
                    continue 'chain;
                }

                if ext_len == 0 {
                    continue;
                }

                if ext_type == 0 {
                    let translated = self.translate_extent(target_part, block, u64::from(ext_len))?;
                    for tr in translated {
                        raw_runs.push((tr.lba, tr.len));
                    }
                } else {
                    // Type 1 (allocated, not recorded) and Type 2 (not allocated) read as zeros.
                    raw_runs.push((None, u64::from(ext_len)));
                }
            }
            break;
        }

        Ok(finalize_runs(raw_runs, info_len))
    }

    fn read_dir_fids(&self, dir: &ParsedEntry) -> Result<Vec<FidEntry>> {
        if dir.size == 0 {
            return Ok(Vec::new());
        }
        if dir.size > MAX_DIR_BYTES as u64 {
            return Err(Error::malformed(format!(
                "UDF directory size {} exceeds limit",
                dir.size
            )));
        }
        let dir_bytes = match &dir.data {
            EntryData::Inline(bytes) => bytes.clone(),
            EntryData::Extents(runs) => read_runs_bytes(&self.reader, runs, dir.size as usize)?,
        };

        let mut fids = Vec::new();
        let mut off = 0usize;
        while off < dir_bytes.len() {
            if off + 38 > dir_bytes.len() {
                return Err(Error::malformed("truncated UDF File Identifier Descriptor"));
            }
            let slice = &dir_bytes[off..];
            let tag = parse_tag(slice)?;
            if tag.id != TAG_FID {
                return Err(Error::malformed(format!(
                    "expected UDF FID (257) at dir offset {off}, got tag {}",
                    tag.id
                )));
            }

            let characteristics = slice[18];
            let l_fi = slice[19] as usize;
            let icb = parse_long_ad(&slice[20..36]);
            let l_iu = le_u16(&slice[36..38]) as usize;

            let name_start = 38usize
                .checked_add(l_iu)
                .ok_or_else(|| Error::malformed("UDF FID l_iu overflow"))?;
            let name_end = name_start
                .checked_add(l_fi)
                .ok_or_else(|| Error::malformed("UDF FID l_fi overflow"))?;
            let padded_len = name_end.div_ceil(4) * 4;
            if name_end > slice.len() {
                return Err(Error::malformed("UDF FID name exceeds directory size"));
            }

            off = off.saturating_add(padded_len);

            if characteristics & (FID_DELETED | FID_PARENT) != 0 {
                continue;
            }
            let name = decode_cs0(&slice[name_start..name_end])?;
            if name.is_empty() {
                continue;
            }
            fids.push(FidEntry {
                name,
                is_dir_hint: characteristics & FID_DIR != 0,
                icb,
            });
        }
        // Keep `is_dir_hint` usable for diagnostics/future optimizations without warning.
        let _ = fids.first().map(|f| f.is_dir_hint);
        Ok(fids)
    }
}

trait PartitionMetaCopy {
    fn copied_meta_info(&self) -> Option<Partition>;
}

impl PartitionMetaCopy for Option<&Partition> {
    fn copied_meta_info(&self) -> Option<Partition> {
        match self {
            Some(Partition::Metadata {
                phys_start_sector,
                phys_length_sectors,
                meta_file_loc,
                mirror_file_loc,
                mirror_tried,
                use_mirror,
                ..
            }) => Some(Partition::Metadata {
                phys_start_sector: *phys_start_sector,
                phys_length_sectors: *phys_length_sectors,
                meta_file_loc: *meta_file_loc,
                mirror_file_loc: *mirror_file_loc,
                primary_runs: None,
                mirror_runs: None,
                mirror_tried: *mirror_tried,
                use_mirror: *use_mirror,
            }),
            _ => None,
        }
    }
}

struct ParsedVds {
    pvd_volume_id: Option<String>,
    logical_volume_id: String,
    revision: u16,
    block_size: u32,
    fsd_ad: LongAd,
    partitions: HashMap<u16, PartitionDesc>,
    part_maps: Vec<PartitionMapSpec>,
}

fn parse_vds(reader: &Arc<Mutex<Box<dyn SectorReader>>>, initial: ExtentAd) -> Result<ParsedVds> {
    let mut best_pvd: Option<(u32, String)> = None;
    let mut best_lvd: Option<(u32, String, u16, u32, LongAd, Vec<PartitionMapSpec>)> = None;
    let mut partitions: HashMap<u16, PartitionDesc> = HashMap::new();

    let mut cur_ext = initial;
    let mut visited_extents: HashSet<(u32, u32)> = HashSet::new();
    let mut vdp_hops = 0usize;
    let mut total_scanned = 0usize;
    let mut sector = [0u8; SECTOR];

    'vds: loop {
        if cur_ext.len < SECTOR as u32 {
            break;
        }
        if !visited_extents.insert((cur_ext.loc, cur_ext.len)) {
            return Err(Error::malformed("UDF Volume Descriptor Sequence loop detected"));
        }
        let sectors = (cur_ext.len as usize) / SECTOR;
        for i in 0..sectors {
            total_scanned += 1;
            if total_scanned > MAX_VDS_SECTORS {
                return Err(Error::malformed("UDF Volume Descriptor Sequence exceeds sector limit"));
            }
            let lba = u64::from(cur_ext.loc)
                .checked_add(i as u64)
                .ok_or_else(|| Error::malformed("UDF VDS LBA overflow"))?;
            read_physical_sector(reader, lba, &mut sector)?;

            let Ok(tag) = parse_tag(&sector) else {
                // Stop scanning on an uninitialized/invalid descriptor at the tail of a VDS extent.
                break 'vds;
            };

            match tag.id {
                TAG_TD => break 'vds,
                TAG_VDP => {
                    vdp_hops += 1;
                    if vdp_hops > MAX_VDP_HOPS {
                        return Err(Error::malformed("UDF VDP continuation limit exceeded"));
                    }
                    cur_ext = parse_extent_ad(&sector[20..28]);
                    continue 'vds;
                }
                TAG_PVD => {
                    let vds_num = le_u32(&sector[16..20]);
                    let vol_id = decode_dstring(&sector[24..56]).unwrap_or_default();
                    if best_pvd.as_ref().is_none_or(|(prev, _)| vds_num >= *prev) {
                        best_pvd = Some((vds_num, vol_id));
                    }
                }
                TAG_PD => {
                    let vds_num = le_u32(&sector[16..20]);
                    let part_num = le_u16(&sector[22..24]);
                    let start_sector = u64::from(le_u32(&sector[188..192]));
                    let length_sectors = u64::from(le_u32(&sector[192..196]));
                    let replace = partitions
                        .get(&part_num)
                        .is_none_or(|prev| vds_num >= prev.vds_num);
                    if replace {
                        partitions.insert(part_num, PartitionDesc {
                            vds_num,
                            start_sector,
                            length_sectors,
                        });
                    }
                }
                TAG_LVD => {
                    let vds_num = le_u32(&sector[16..20]);
                    if best_lvd.as_ref().is_some_and(|(prev, ..)| vds_num < *prev) {
                        continue;
                    }
                    let lv_id = decode_dstring(&sector[84..212])?;
                    let block_size = le_u32(&sector[212..216]);
                    let revision = le_u16(&sector[240..242]);
                    let fsd_ad = parse_long_ad(&sector[248..264]);
                    let map_table_len = le_u32(&sector[264..268]) as usize;
                    let num_maps = le_u32(&sector[268..272]) as usize;

                    let map_end = 440usize
                        .checked_add(map_table_len)
                        .ok_or_else(|| Error::malformed("UDF LVD partition map table overflow"))?;
                    if map_end > sector.len() {
                        return Err(Error::malformed("UDF LVD partition map table exceeds sector"));
                    }
                    let maps = parse_partition_maps(&sector[440..map_end], num_maps)?;
                    best_lvd = Some((vds_num, lv_id, revision, block_size, fsd_ad, maps));
                }
                _ => {}
            }
        }
        break;
    }

    let (_, logical_volume_id, revision, block_size, fsd_ad, part_maps) =
        best_lvd.ok_or_else(|| Error::malformed("UDF Logical Volume Descriptor not found in VDS"))?;
    if partitions.is_empty() {
        return Err(Error::malformed("UDF Partition Descriptor not found in VDS"));
    }

    Ok(ParsedVds {
        pvd_volume_id: best_pvd.map(|(_, id)| id),
        logical_volume_id,
        revision,
        block_size,
        fsd_ad,
        partitions,
        part_maps,
    })
}

fn parse_partition_maps(table: &[u8], count: usize) -> Result<Vec<PartitionMapSpec>> {
    let mut maps = Vec::with_capacity(count.min(16));
    let mut off = 0usize;

    for _ in 0..count {
        if off + 2 > table.len() {
            return Err(Error::malformed("truncated UDF partition map table"));
        }
        let map_type = table[off];
        let map_len = table[off + 1] as usize;
        if map_len < 2 || off + map_len > table.len() {
            return Err(Error::malformed(format!(
                "invalid UDF partition map length {map_len}"
            )));
        }
        let slice = &table[off..off + map_len];
        off += map_len;

        match map_type {
            1 => {
                if map_len < 6 {
                    return Err(Error::malformed("truncated Type 1 UDF partition map"));
                }
                let part_num = le_u16(&slice[4..6]);
                maps.push(PartitionMapSpec::Physical { part_num });
            }
            2 => {
                if map_len < 64 {
                    return Err(Error::malformed("truncated Type 2 UDF partition map"));
                }
                // Partition Type Identifier regid: bytes 4..36; identifier string in bytes 5..28.
                let ident = regid_identifier(&slice[4..36]);
                let part_num = le_u16(&slice[38..40]);
                if ident == b"*UDF Sparable Partition" {
                    // Per contract, treat sparable partitions as physical partitions.
                    maps.push(PartitionMapSpec::Physical { part_num });
                } else if ident == b"*UDF Metadata Partition" {
                    let meta_file_loc = le_u32(&slice[40..44]);
                    let mirror_file_loc = le_u32(&slice[44..48]);
                    maps.push(PartitionMapSpec::Metadata {
                        part_num,
                        meta_file_loc,
                        mirror_file_loc,
                    });
                } else {
                    let ident_str = String::from_utf8_lossy(ident);
                    return Err(Error::malformed(format!(
                        "unsupported UDF Type 2 partition map `{ident_str}`"
                    )));
                }
            }
            other => {
                return Err(Error::malformed(format!(
                    "unsupported UDF partition map type {other}"
                )));
            }
        }
    }

    Ok(maps)
}

fn regid_identifier(regid: &[u8]) -> &[u8] {
    let raw = &regid[1..24];
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    &raw[..end]
}

fn ad_stride(ad_kind: u8) -> Result<usize> {
    match ad_kind {
        0 => Ok(8),
        1 => Ok(16),
        2 => Ok(20),
        other => Err(Error::malformed(format!("unsupported UDF AD type {other}"))),
    }
}

/// Returns `(extent_type, extent_length, logical_block, Option<partition_ref>)`.
fn parse_single_ad(bytes: &[u8], ad_kind: u8) -> Result<(u8, u32, u32, Option<u16>)> {
    match ad_kind {
        0 => {
            let len_and_type = le_u32(&bytes[0..4]);
            let block = le_u32(&bytes[4..8]);
            Ok(((len_and_type >> 30) as u8, len_and_type & 0x3FFF_FFFF, block, None))
        }
        1 => {
            let ad = parse_long_ad(bytes);
            Ok((ad.extent_type(), ad.len(), ad.block, Some(ad.part_ref)))
        }
        2 => {
            let len_and_type = le_u32(&bytes[0..4]);
            let ext_type = (len_and_type >> 30) as u8;
            let ext_len = len_and_type & 0x3FFF_FFFF;
            let info_len = le_u32(&bytes[8..12]);
            let effective_len = if ext_type != 3 && info_len > 0 { info_len } else { ext_len };
            let block = le_u32(&bytes[12..16]);
            let part_ref = le_u16(&bytes[16..18]);
            Ok((ext_type, effective_len, block, Some(part_ref)))
        }
        other => Err(Error::malformed(format!("unsupported UDF AD type {other}"))),
    }
}

fn phys_block_to_lba(
    part_start: u64,
    part_len: u64,
    block: u32,
    sectors_per_block: u64,
) -> Result<u64> {
    let rel_sector = u64::from(block)
        .checked_mul(sectors_per_block)
        .ok_or_else(|| Error::malformed("UDF block sector offset overflow"))?;
    if part_len > 0 && rel_sector >= part_len {
        return Err(Error::malformed(format!(
            "UDF block {block} (sector offset {rel_sector}) exceeds partition length {part_len}"
        )));
    }
    part_start
        .checked_add(rel_sector)
        .ok_or_else(|| Error::malformed("UDF LBA overflow"))
}

struct DescriptorTag {
    id: u16,
    location: u32,
}

fn parse_tag(buf: &[u8]) -> Result<DescriptorTag> {
    if buf.len() < 16 {
        return Err(Error::malformed("UDF descriptor tag truncated"));
    }
    let id = le_u16(&buf[0..2]);
    let checksum = buf[4];
    let computed_sum = buf[0..4]
        .iter()
        .chain(&buf[5..16])
        .fold(0u8, |acc, &b| acc.wrapping_add(b));
    if computed_sum != checksum {
        return Err(Error::malformed(format!(
            "UDF descriptor tag {id} checksum mismatch (expected {checksum:#x}, got {computed_sum:#x})"
        )));
    }

    let crc = le_u16(&buf[8..10]);
    let crc_len = le_u16(&buf[10..12]) as usize;
    if crc_len > 0 {
        let crc_end = 16usize
            .checked_add(crc_len)
            .ok_or_else(|| Error::malformed("UDF CRC length overflow"))?;
        if crc_end > buf.len() {
            return Err(Error::malformed("UDF descriptor CRC length exceeds buffer"));
        }
        let actual_crc = udf_crc(&buf[16..crc_end]);
        if actual_crc != crc {
            return Err(Error::malformed(format!(
                "UDF descriptor tag {id} CRC mismatch (expected {crc:#06x}, got {actual_crc:#06x})"
            )));
        }
    }

    Ok(DescriptorTag {
        id,
        location: le_u32(&buf[12..16]),
    })
}

/// ECMA-167 / ITU-T CRC-16 (polynomial 0x1021, init 0x0000).
pub(crate) fn udf_crc(data: &[u8]) -> u16 {
    const TABLE: [u16; 256] = {
        let mut t = [0u16; 256];
        let mut i = 0usize;
        while i < 256 {
            let mut crc = (i as u16) << 8;
            let mut b = 0;
            while b < 8 {
                if crc & 0x8000 != 0 {
                    crc = (crc << 1) ^ 0x1021;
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

    let mut crc = 0u16;
    for &byte in data {
        let idx = ((crc >> 8) ^ u16::from(byte)) as usize;
        crc = (crc << 8) ^ TABLE[idx];
    }
    crc
}

/// Decode an OSTA UDF CS0 `dstring` (fixed-length buffer whose final byte holds the length).
pub(crate) fn decode_dstring(field: &[u8]) -> Result<String> {
    if field.is_empty() {
        return Ok(String::new());
    }
    let len = field[field.len() - 1] as usize;
    if len == 0 {
        return Ok(String::new());
    }
    if len > field.len() - 1 {
        return Err(Error::malformed(format!(
            "UDF dstring length {len} exceeds field capacity {}",
            field.len() - 1
        )));
    }
    decode_cs0(&field[..len])
}

/// Decode OSTA UDF CS0 compressed Unicode (`[compression_id, payload...]`).
pub(crate) fn decode_cs0(bytes: &[u8]) -> Result<String> {
    let Some((&comp_id, payload)) = bytes.split_first() else {
        return Ok(String::new());
    };
    match comp_id {
        8 => Ok(payload.iter().map(|&b| char::from(b)).collect()),
        16 => {
            if !payload.len().is_multiple_of(2) {
                return Err(Error::malformed("UDF CS0 16-bit string has odd byte length"));
            }
            let units = payload
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&c| u16::from_be_bytes(c));
            Ok(char::decode_utf16(units)
                .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
                .collect())
        }
        254 | 255 => Ok(String::new()),
        other => Err(Error::malformed(format!("invalid UDF CS0 compression ID {other}"))),
    }
}

fn parse_extent_ad(b: &[u8]) -> ExtentAd {
    ExtentAd {
        len: le_u32(&b[0..4]),
        loc: le_u32(&b[4..8]),
    }
}

fn parse_long_ad(b: &[u8]) -> LongAd {
    LongAd {
        len_and_type: le_u32(&b[0..4]),
        block: le_u32(&b[4..8]),
        part_ref: le_u16(&b[8..10]),
    }
}

fn read_physical_sector(
    reader: &Arc<Mutex<Box<dyn SectorReader>>>,
    lba: u64,
    buf: &mut [u8; SECTOR],
) -> Result<()> {
    read_physical_bytes(reader, lba, buf)
}

fn read_physical_bytes(
    reader: &Arc<Mutex<Box<dyn SectorReader>>>,
    lba: u64,
    buf: &mut [u8],
) -> Result<()> {
    debug_assert!(buf.len().is_multiple_of(SECTOR));
    let sectors = (buf.len() / SECTOR) as u64;
    let mut guard = reader.lock().map_err(|_| Error::other("sector reader lock poisoned"))?;
    let total = guard.sector_count();
    if lba.checked_add(sectors).is_none_or(|end| end > total) {
        return Err(Error::malformed(format!(
            "UDF read at LBA {lba} ({sectors} sectors) exceeds disc size {total}"
        )));
    }
    guard.read_sectors(lba, buf)
}

fn read_runs_bytes(
    reader: &Arc<Mutex<Box<dyn SectorReader>>>,
    runs: &[FileRun],
    total_size: usize,
) -> Result<Vec<u8>> {
    let mut out = vec![0u8; total_size];
    let mut scratch = Vec::new();
    for run in runs {
        let dst_start = run.file_offset as usize;
        let dst_len = (run.len as usize).min(total_size.saturating_sub(dst_start));
        if dst_len == 0 {
            continue;
        }
        let Some(lba) = run.lba else {
            continue;
        };
        let read_len = dst_len.div_ceil(SECTOR) * SECTOR;
        if scratch.len() < read_len {
            scratch.resize(read_len, 0);
        }
        read_physical_bytes(reader, lba, &mut scratch[..read_len])?;
        out[dst_start..dst_start + dst_len].copy_from_slice(&scratch[..dst_len]);
    }
    Ok(out)
}

fn le_u16(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}

fn le_u32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

fn le_u64(b: &[u8]) -> u64 {
    u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_matches_ecma167_ccitt_vector() {
        // Standard ITU-T CRC-16 (poly 0x1021, init 0) of ASCII "123456789" is 0x31C3.
        assert_eq!(udf_crc(b"123456789"), 0x31C3);
        assert_eq!(udf_crc(&[]), 0x0000);
    }

    #[test]
    fn cs0_and_dstring_decoding() {
        assert_eq!(decode_cs0(&[8, b'A', 0xE9]).unwrap(), "Aé");
        assert_eq!(decode_cs0(&[16, 0x00, b'B', 0x30, 0x42]).unwrap(), "Bあ");
        assert_eq!(decode_cs0(&[254]).unwrap(), "");
        assert_eq!(decode_cs0(&[]).unwrap(), "");

        // Invalid compression ID and odd 16-bit payload must error cleanly.
        assert!(matches!(decode_cs0(&[42, b'X']), Err(Error::Malformed(_))));
        assert!(matches!(decode_cs0(&[16, 0x00, b'A', 0x00]), Err(Error::Malformed(_))));

        // Valid dstring and overflowing dstring length.
        let mut field = [0u8; 32];
        field[0] = 8;
        field[1..5].copy_from_slice(b"DISC");
        field[31] = 5;
        assert_eq!(decode_dstring(&field).unwrap(), "DISC");

        field[31] = 32; // exceeds capacity 31
        assert!(matches!(decode_dstring(&field), Err(Error::Malformed(_))));
    }
}
