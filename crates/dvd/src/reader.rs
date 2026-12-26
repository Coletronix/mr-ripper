//! VTS-relative sector to disc/virtual LBA mapping and `folder_reader`.

use mrr_core::{DiscFs, Error, Extent, ReadSeek, Result, SECTOR, SectorReader};
use std::collections::HashMap;
use std::io::SeekFrom;

/// A contiguous run of sectors belonging to a single VOB file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VobExtent {
    /// Start sector relative to the start of `VTS_XX_1.VOB`.
    pub vts_sector: u64,
    /// Disc LBA (or virtual LBA for a folder source).
    pub disc_lba: u64,
    /// Number of 2048-byte sectors in this run.
    pub sectors: u64,
    /// Path inside `DiscFs` (e.g. `VIDEO_TS/VTS_01_1.VOB`).
    pub path: String,
    /// Byte offset inside that file where this extent starts.
    pub file_offset: u64,
}

/// Maps VTS-relative sectors (`0..total_sectors`) to absolute disc (or virtual) LBAs.
#[derive(Clone, Debug, Default)]
pub struct VtsVobMap {
    pub extents: Vec<VobExtent>,
    pub total_sectors: u64,
}

impl VtsVobMap {
    /// Translate a VTS-relative sector into `(disc_lba, max_contiguous_sectors)` within one extent.
    pub fn resolve(&self, vts_sector: u64) -> Option<(u64, u64)> {
        let idx = self
            .extents
            .partition_point(|e| e.vts_sector + e.sectors <= vts_sector);
        let ext = self.extents.get(idx)?;
        if vts_sector < ext.vts_sector || vts_sector >= ext.vts_sector + ext.sectors {
            return None;
        }
        let delta = vts_sector - ext.vts_sector;
        Some((ext.disc_lba + delta, ext.sectors - delta))
    }

    /// Translate a VTS-relative sector range `[start..=end]` into coalesced disc LBA `(lba, count)` runs.
    pub fn sector_range_to_lbas(&self, start: u64, end_inclusive: u64) -> Vec<(u64, u64)> {
        let mut runs: Vec<(u64, u64)> = Vec::new();
        let mut cur = start;
        while cur <= end_inclusive {
            let Some((lba, avail)) = self.resolve(cur) else {
                break;
            };
            let take = avail.min(end_inclusive - cur + 1);
            if let Some(last) = runs.last_mut()
                && last.0 + last.1 == lba
            {
                last.1 += take;
            } else {
                runs.push((lba, take));
            }
            cur += take;
        }
        runs
    }
}

/// Build a `VtsVobMap` for title set `vts_nr` (1..=99) by probing `VTS_XX_1.VOB..9.VOB`.
///
/// For real discs/ISOs (`DiscFs::extents` returns `Some`), uses actual disc LBAs.
/// For folder sources (`DiscFs::extents` returns `None`), assigns monotonic virtual LBAs
/// starting from `*next_virtual_lba` so `folder_reader` can serve them back.
pub fn build_vts_vob_map(
    fs: &mut dyn DiscFs,
    video_ts_prefix: &str,
    vts_nr: u8,
    next_virtual_lba: &mut u64,
    virtual_map: &mut Vec<VirtualFileRegion>,
) -> Result<VtsVobMap> {
    let mut map = VtsVobMap::default();

    for part in 1u8..=9 {
        let name = format!("VTS_{vts_nr:02}_{part}.VOB");
        let path = crate::ifo::join_video_ts(video_ts_prefix, &name);
        let Ok(file_size) = fs.size(&path) else {
            break;
        };
        let file_sectors = file_size / SECTOR as u64;
        if file_sectors == 0 {
            continue;
        }

        match fs.extents(&path)? {
            Some(extents) => {
                let mut file_off = 0u64;
                for Extent { lba, bytes } in extents {
                    let ext_sectors = bytes / SECTOR as u64;
                    if ext_sectors == 0 {
                        continue;
                    }
                    map.extents.push(VobExtent {
                        vts_sector: map.total_sectors,
                        disc_lba: lba,
                        sectors: ext_sectors,
                        path: path.clone(),
                        file_offset: file_off,
                    });
                    map.total_sectors += ext_sectors;
                    file_off += ext_sectors * SECTOR as u64;
                }
            }
            None => {
                let start_lba = *next_virtual_lba;
                *next_virtual_lba += file_sectors;
                map.extents.push(VobExtent {
                    vts_sector: map.total_sectors,
                    disc_lba: start_lba,
                    sectors: file_sectors,
                    path: path.clone(),
                    file_offset: 0,
                });
                virtual_map.push(VirtualFileRegion {
                    start_lba,
                    sectors: file_sectors,
                    path,
                });
                map.total_sectors += file_sectors;
            }
        }
    }

    Ok(map)
}

#[derive(Clone, Debug)]
pub struct VirtualFileRegion {
    pub start_lba: u64,
    pub sectors: u64,
    pub path: String,
}

/// Presents a `VIDEO_TS` folder (`DiscFs`) through the virtual LBAs recorded during `scan`.
pub struct FolderSectorReader {
    fs: Box<dyn DiscFs>,
    regions: Vec<VirtualFileRegion>,
    total_sectors: u64,
    open_files: HashMap<String, Box<dyn ReadSeek>>,
}

impl FolderSectorReader {
    pub(crate) fn new(fs: Box<dyn DiscFs>, regions: Vec<VirtualFileRegion>) -> Self {
        let total_sectors = regions
            .iter()
            .map(|r| r.start_lba + r.sectors)
            .max()
            .unwrap_or(0);
        Self {
            fs,
            regions,
            total_sectors,
            open_files: HashMap::new(),
        }
    }
}

impl SectorReader for FolderSectorReader {
    fn sector_count(&self) -> u64 {
        self.total_sectors
    }

    fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
        if !buf.len().is_multiple_of(SECTOR) {
            return Err(Error::other("read_sectors buffer must be a multiple of 2048 bytes"));
        }
        let mut remaining_sectors = (buf.len() / SECTOR) as u64;
        let mut cur_lba = lba;
        let mut buf_off = 0usize;

        while remaining_sectors > 0 {
            let idx = self
                .regions
                .partition_point(|r| r.start_lba + r.sectors <= cur_lba);
            let region = self.regions.get(idx).ok_or_else(|| Error::BadSector {
                lba: cur_lba,
                reason: "LBA outside virtual VIDEO_TS map".to_owned(),
            })?;
            if cur_lba < region.start_lba || cur_lba >= region.start_lba + region.sectors {
                return Err(Error::BadSector {
                    lba: cur_lba,
                    reason: "LBA in gap of virtual VIDEO_TS map".to_owned(),
                });
            }

            let offset_in_region = cur_lba - region.start_lba;
            let take_sectors = (region.sectors - offset_in_region).min(remaining_sectors);
            let take_bytes = (take_sectors as usize) * SECTOR;

            let path = region.path.clone();
            if !self.open_files.contains_key(&path) {
                let handle = self.fs.open(&path)?;
                self.open_files.insert(path.clone(), handle);
            }
            let file = self
                .open_files
                .get_mut(&path)
                .ok_or_else(|| Error::NotFound(path.clone()))?;

            file.seek(SeekFrom::Start(offset_in_region * SECTOR as u64))?;
            file.read_exact(&mut buf[buf_off..buf_off + take_bytes])?;

            cur_lba += take_sectors;
            buf_off += take_bytes;
            remaining_sectors -= take_sectors;
        }

        Ok(())
    }
}
