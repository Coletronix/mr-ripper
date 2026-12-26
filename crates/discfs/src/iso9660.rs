//! ISO 9660 (ECMA-119) and Joliet file system reader.

use crate::stream::{ExtentReader, FileRun, finalize_runs, runs_to_extents};
use mrr_core::{DirEntry, Error, Extent, ReadSeek, Result, SECTOR, SectorReader};
use std::sync::{Arc, Mutex};

const MAX_VOLUME_DESCRIPTORS: u64 = 256;
const MAX_DIR_BYTES: usize = 64 * 1024 * 1024;

const FLAG_DIRECTORY: u8 = 0x02;
const FLAG_ASSOCIATED: u8 = 0x04;
const FLAG_MULTI_EXTENT: u8 = 0x80;

#[derive(Clone, Debug)]
struct IsoNode {
    name: String,
    is_dir: bool,
    size: u64,
    runs: Vec<FileRun>,
}

struct PendingMulti {
    name: String,
    parts: Vec<(Option<u64>, u64)>,
    total: u64,
}

pub(crate) struct IsoFs {
    reader: Arc<Mutex<Box<dyn SectorReader>>>,
    volume_label: String,
    joliet: bool,
    root: IsoNode,
}

impl IsoFs {
    pub(crate) fn mount(reader: Arc<Mutex<Box<dyn SectorReader>>>) -> Result<Self> {
        let total_sectors = {
            let guard = reader.lock().map_err(|_| Error::other("sector reader lock poisoned"))?;
            guard.sector_count()
        };
        if total_sectors <= 16 {
            return Err(Error::malformed("image too small to contain ISO 9660 volume descriptors"));
        }

        let mut pvd: Option<(String, IsoNode)> = None;
        let mut joliet: Option<(u8, String, IsoNode)> = None;
        let mut buf = [0u8; SECTOR];

        let max_lba = total_sectors.min(16 + MAX_VOLUME_DESCRIPTORS);
        for lba in 16..max_lba {
            read_sector(&reader, lba, &mut buf)?;

            if &buf[1..6] != b"CD001" {
                // Stop scanning once we leave the CD001 descriptor set.
                break;
            }
            let vd_type = buf[0];
            if vd_type == 255 {
                break;
            }

            if vd_type == 1 && pvd.is_none() {
                let block_size = le_u16(&buf[128..130]) as usize;
                if block_size != SECTOR {
                    return Err(Error::malformed(format!(
                        "unsupported ISO 9660 logical block size {block_size}"
                    )));
                }
                let label = decode_iso_label(&buf[40..72]);
                let root = parse_root_record(&buf[156..190])?;
                pvd = Some((label, root));
            } else if vd_type == 2
                && let Some(level) = joliet_level(&buf[88..120])
            {
                let block_size = le_u16(&buf[128..130]) as usize;
                if block_size != SECTOR {
                    return Err(Error::malformed(format!(
                        "unsupported Joliet logical block size {block_size}"
                    )));
                }
                let label = decode_utf16be_trimmed(&buf[40..72]);
                let root = parse_root_record(&buf[156..190])?;
                if joliet.as_ref().is_none_or(|(prev, _, _)| level > *prev) {
                    joliet = Some((level, label, root));
                }
            }
        }

        if let Some((_, label, root)) = joliet {
            Ok(Self { reader, volume_label: label, joliet: true, root })
        } else if let Some((label, root)) = pvd {
            Ok(Self { reader, volume_label: label, joliet: false, root })
        } else {
            Err(Error::malformed("no ISO 9660 primary or Joliet volume descriptor found"))
        }
    }

    pub(crate) fn is_joliet(&self) -> bool {
        self.joliet
    }

    pub(crate) fn volume_label(&self) -> String {
        self.volume_label.clone()
    }

    pub(crate) fn list(&mut self, dir: &str) -> Result<Vec<DirEntry>> {
        let node = self.resolve(dir)?;
        if !node.is_dir {
            return Err(Error::NotFound(dir.to_owned()));
        }
        let children = self.read_dir(&node)?;
        let mut entries: Vec<DirEntry> = children
            .into_iter()
            .map(|c| DirEntry {
                name: c.name,
                is_dir: c.is_dir,
                size: if c.is_dir { 0 } else { c.size },
            })
            .collect();
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(entries)
    }

    pub(crate) fn size(&mut self, path: &str) -> Result<u64> {
        let node = self.resolve(path)?;
        if node.is_dir {
            return Err(Error::NotFound(path.to_owned()));
        }
        Ok(node.size)
    }

    pub(crate) fn open(&mut self, path: &str) -> Result<Box<dyn ReadSeek>> {
        let node = self.resolve(path)?;
        if node.is_dir {
            return Err(Error::NotFound(path.to_owned()));
        }
        Ok(Box::new(ExtentReader::new(Arc::clone(&self.reader), node.runs, node.size)))
    }

    pub(crate) fn extents(&mut self, path: &str) -> Result<Option<Vec<Extent>>> {
        let node = self.resolve(path)?;
        if node.is_dir {
            return Err(Error::NotFound(path.to_owned()));
        }
        Ok(Some(runs_to_extents(&node.runs)))
    }

    fn resolve(&self, path: &str) -> Result<IsoNode> {
        let mut current = self.root.clone();
        for part in path.split('/').filter(|p| !p.is_empty() && *p != ".") {
            if part == ".." {
                return Err(Error::NotFound(path.to_owned()));
            }
            if !current.is_dir {
                return Err(Error::NotFound(path.to_owned()));
            }
            let children = self.read_dir(&current)?;
            let matched = children
                .iter()
                .find(|c| c.name == part)
                .or_else(|| children.iter().find(|c| name_eq_ignore_case(&c.name, part)))
                .cloned()
                .ok_or_else(|| Error::NotFound(path.to_owned()))?;
            current = matched;
        }
        Ok(current)
    }

    fn read_dir(&self, dir: &IsoNode) -> Result<Vec<IsoNode>> {
        if dir.size == 0 {
            return Ok(Vec::new());
        }
        if dir.size > MAX_DIR_BYTES as u64 {
            return Err(Error::malformed(format!(
                "ISO 9660 directory size {} exceeds limit",
                dir.size
            )));
        }

        let dir_bytes = read_runs_to_vec(&self.reader, &dir.runs, dir.size as usize)?;
        let mut nodes = Vec::new();
        let mut pending_multi: Option<PendingMulti> = None;

        let mut sector_off = 0usize;
        while sector_off < dir_bytes.len() {
            let sector_end = (sector_off + SECTOR).min(dir_bytes.len());
            let mut off = sector_off;

            while off < sector_end {
                let rec_len = dir_bytes[off] as usize;
                if rec_len == 0 {
                    break;
                }
                if rec_len < 34 || off + rec_len > sector_end {
                    return Err(Error::malformed(format!(
                        "invalid ISO 9660 directory record length {rec_len} at offset {off}"
                    )));
                }
                let rec = &dir_bytes[off..off + rec_len];
                off += rec_len;

                let xar_len = u64::from(rec[1]);
                let extent_lba = u64::from(le_u32(&rec[2..6]))
                    .checked_add(xar_len)
                    .ok_or_else(|| Error::malformed("ISO 9660 extent LBA overflow"))?;
                let data_len = u64::from(le_u32(&rec[10..14]));
                let flags = rec[25];
                let fi_len = rec[32] as usize;

                if 33 + fi_len > rec_len {
                    return Err(Error::malformed("ISO 9660 file identifier exceeds record length"));
                }
                let fi = &rec[33..33 + fi_len];

                // Skip `.` (0x00), `..` (0x01), and associated files.
                if (fi_len == 1 && (fi[0] == 0x00 || fi[0] == 0x01)) || (flags & FLAG_ASSOCIATED != 0) {
                    continue;
                }

                let is_dir = flags & FLAG_DIRECTORY != 0;
                let is_multi = flags & FLAG_MULTI_EXTENT != 0;
                let name = decode_file_identifier(fi, self.joliet, is_dir)?;
                if name.is_empty() {
                    continue;
                }

                if is_dir {
                    if pending_multi.is_some() {
                        return Err(Error::malformed("unterminated multi-extent ISO 9660 file"));
                    }
                    let runs = finalize_runs([(Some(extent_lba), data_len)], data_len);
                    nodes.push(IsoNode { name, is_dir: true, size: data_len, runs });
                } else if is_multi {
                    match &mut pending_multi {
                        Some(pending) if pending.name == name => {
                            pending.parts.push((Some(extent_lba), data_len));
                            pending.total = pending
                                .total
                                .checked_add(data_len)
                                .ok_or_else(|| Error::malformed("ISO 9660 file size overflow"))?;
                        }
                        Some(_) => {
                            return Err(Error::malformed("mismatched multi-extent ISO 9660 records"));
                        }
                        None => {
                            pending_multi = Some(PendingMulti {
                                name,
                                parts: vec![(Some(extent_lba), data_len)],
                                total: data_len,
                            });
                        }
                    }
                } else if let Some(mut pending) = pending_multi.take() {
                    if pending.name != name {
                        return Err(Error::malformed("mismatched final multi-extent ISO 9660 record"));
                    }
                    pending.parts.push((Some(extent_lba), data_len));
                    let size = pending
                        .total
                        .checked_add(data_len)
                        .ok_or_else(|| Error::malformed("ISO 9660 file size overflow"))?;
                    let runs = finalize_runs(pending.parts, size);
                    nodes.push(IsoNode { name, is_dir: false, size, runs });
                } else {
                    let runs = finalize_runs([(Some(extent_lba), data_len)], data_len);
                    nodes.push(IsoNode { name, is_dir: false, size: data_len, runs });
                }
            }

            sector_off += SECTOR;
        }

        if pending_multi.is_some() {
            return Err(Error::malformed("unterminated multi-extent ISO 9660 file at end of directory"));
        }

        Ok(nodes)
    }
}

fn parse_root_record(rec: &[u8]) -> Result<IsoNode> {
    if rec.len() < 34 {
        return Err(Error::malformed("ISO 9660 root directory record truncated"));
    }
    let rec_len = rec[0] as usize;
    if rec_len < 34 {
        return Err(Error::malformed(format!("invalid ISO 9660 root record length {rec_len}")));
    }
    let flags = rec[25];
    if flags & FLAG_DIRECTORY == 0 {
        return Err(Error::malformed("ISO 9660 root record is not a directory"));
    }
    let xar_len = u64::from(rec[1]);
    let extent_lba = u64::from(le_u32(&rec[2..6]))
        .checked_add(xar_len)
        .ok_or_else(|| Error::malformed("ISO 9660 root LBA overflow"))?;
    let data_len = u64::from(le_u32(&rec[10..14]));
    let runs = finalize_runs([(Some(extent_lba), data_len)], data_len);
    Ok(IsoNode {
        name: String::new(),
        is_dir: true,
        size: data_len,
        runs,
    })
}

fn joliet_level(escape: &[u8]) -> Option<u8> {
    if escape.len() < 3 {
        return None;
    }
    match &escape[..3] {
        [0x25, 0x2F, 0x40] => Some(1),
        [0x25, 0x2F, 0x43] => Some(2),
        [0x25, 0x2F, 0x45] => Some(3),
        _ => None,
    }
}

fn decode_iso_label(bytes: &[u8]) -> String {
    let raw: String = bytes.iter().map(|&b| char::from(b)).collect();
    raw.trim_end_matches([' ', '\0']).to_owned()
}

fn decode_utf16be_trimmed(bytes: &[u8]) -> String {
    let units = bytes.as_chunks::<2>().0.iter().map(|&c| u16::from_be_bytes(c));
    let s: String = char::decode_utf16(units)
        .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect();
    s.trim_end_matches([' ', '\0']).to_owned()
}

fn decode_file_identifier(fi: &[u8], joliet: bool, is_dir: bool) -> Result<String> {
    let mut name = if joliet {
        if !fi.len().is_multiple_of(2) {
            return Err(Error::malformed(format!(
                "odd Joliet file identifier length {}",
                fi.len()
            )));
        }
        let units = fi.as_chunks::<2>().0.iter().map(|&c| u16::from_be_bytes(c));
        char::decode_utf16(units)
            .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect::<String>()
    } else {
        fi.iter().map(|&b| char::from(b)).collect::<String>()
    };

    if !is_dir {
        // Strip ISO 9660 version suffix `;1` (or `;digits`).
        if let Some(semi) = name.rfind(';')
            && !name[semi + 1..].is_empty()
            && name[semi + 1..].bytes().all(|b| b.is_ascii_digit())
        {
            name.truncate(semi);
        }
        // Plain ISO 9660 appends a lone `.` before `;1` when a file has no extension.
        if !joliet && name.ends_with('.') {
            name.pop();
        }
    }

    Ok(name)
}

fn read_sector(reader: &Arc<Mutex<Box<dyn SectorReader>>>, lba: u64, buf: &mut [u8; SECTOR]) -> Result<()> {
    let mut guard = reader.lock().map_err(|_| Error::other("sector reader lock poisoned"))?;
    if lba >= guard.sector_count() {
        return Err(Error::malformed(format!(
            "sector {lba} out of range (disc has {} sectors)",
            guard.sector_count()
        )));
    }
    guard.read_sectors(lba, buf)
}

fn read_runs_to_vec(
    reader: &Arc<Mutex<Box<dyn SectorReader>>>,
    runs: &[FileRun],
    total_size: usize,
) -> Result<Vec<u8>> {
    let mut out = vec![0u8; total_size];
    let mut guard = reader.lock().map_err(|_| Error::other("sector reader lock poisoned"))?;
    let total_sectors = guard.sector_count();
    let mut scratch = Vec::new();

    for run in runs {
        let dst_start = run.file_offset as usize;
        let dst_len = (run.len as usize).min(total_size.saturating_sub(dst_start));
        if dst_len == 0 {
            continue;
        }
        let Some(lba) = run.lba else {
            // Already zeroed.
            continue;
        };
        let sectors = dst_len.div_ceil(SECTOR);
        if lba.checked_add(sectors as u64).is_none_or(|end| end > total_sectors) {
            return Err(Error::malformed(format!(
                "ISO 9660 directory extent at LBA {lba} ({sectors} sectors) exceeds disc size {total_sectors}"
            )));
        }
        let read_len = sectors * SECTOR;
        if scratch.len() < read_len {
            scratch.resize(read_len, 0);
        }
        guard.read_sectors(lba, &mut scratch[..read_len])?;
        out[dst_start..dst_start + dst_len].copy_from_slice(&scratch[..dst_len]);
    }
    Ok(out)
}

pub(crate) fn name_eq_ignore_case(a: &str, b: &str) -> bool {
    if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(b)
    } else {
        a.to_lowercase() == b.to_lowercase()
    }
}

fn le_u16(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}

fn le_u32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}
