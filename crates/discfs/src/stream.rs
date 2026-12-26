//! Seekable, buffered readers over disc extents and inline file data.

use mrr_core::{Error, Extent, SECTOR, SectorReader};
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex};

/// Read-ahead window in sectors (64 * 2048 = 128 KiB, >= 64 KiB contract minimum).
const READAHEAD_SECTORS: usize = 64;
const READAHEAD_BYTES: usize = READAHEAD_SECTORS * SECTOR;

/// Maximum direct unbuffered read chunk in bytes (1 MiB) to keep individual drive reads bounded.
const MAX_DIRECT_READ_BYTES: usize = 512 * SECTOR;

/// One logical segment of a file, either backed by consecutive disc sectors or sparse zeros.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileRun {
    /// Cumulative byte offset within the file where this run starts.
    pub file_offset: u64,
    /// Length of this run in bytes.
    pub len: u64,
    /// Starting disc LBA, or `None` for an unrecorded/sparse run that reads as zero.
    pub lba: Option<u64>,
}

/// Convert `FileRun`s into public `Extent`s (allocated runs only, coalescing adjacent sectors).
pub(crate) fn runs_to_extents(runs: &[FileRun]) -> Vec<Extent> {
    let mut out: Vec<Extent> = Vec::new();
    for run in runs {
        let Some(lba) = run.lba else { continue };
        if run.len == 0 {
            continue;
        }
        if let Some(last) = out.last_mut()
            && last.bytes.is_multiple_of(SECTOR as u64)
            && last.lba.checked_add(last.bytes / SECTOR as u64) == Some(lba)
            && let Some(merged) = last.bytes.checked_add(run.len)
        {
            last.bytes = merged;
            continue;
        }
        out.push(Extent { lba, bytes: run.len });
    }
    out
}

/// Coalesce adjacent runs that are contiguous on disc (or both sparse) and compute `file_offset`s.
pub(crate) fn finalize_runs(raw: impl IntoIterator<Item = (Option<u64>, u64)>, max_size: u64) -> Vec<FileRun> {
    let mut runs: Vec<FileRun> = Vec::new();
    let mut offset: u64 = 0;

    for (lba, len) in raw {
        if offset >= max_size {
            break;
        }
        let take = len.min(max_size - offset);
        if take == 0 {
            continue;
        }

        if let Some(last) = runs.last_mut() {
            let can_merge = match (last.lba, lba) {
                (Some(prev_lba), Some(next_lba)) => {
                    last.len.is_multiple_of(SECTOR as u64)
                        && prev_lba.checked_add(last.len / SECTOR as u64) == Some(next_lba)
                }
                (None, None) => true,
                _ => false,
            };
            if can_merge && let Some(merged) = last.len.checked_add(take) {
                last.len = merged;
                offset += take;
                continue;
            }
        }

        runs.push(FileRun { file_offset: offset, len: take, lba });
        offset += take;
    }

    // Per ECMA-167 4/12.1, any bytes beyond the last allocation descriptor up to information_length
    // are unrecorded and read as zero.
    if offset < max_size {
        let tail = max_size - offset;
        if let Some(last) = runs.last_mut()
            && last.lba.is_none()
            && let Some(merged) = last.len.checked_add(tail)
        {
            last.len = merged;
        } else {
            runs.push(FileRun { file_offset: offset, len: tail, lba: None });
        }
    }

    runs
}

/// Reader for an extent-backed file on disc.
///
/// Seeks in O(log n) over the file's runs, reads ahead in 128 KiB chunks for small/unaligned
/// reads, and reads directly into the caller's slice without an extra copy for large aligned reads.
pub(crate) struct ExtentReader {
    reader: Arc<Mutex<Box<dyn SectorReader>>>,
    runs: Vec<FileRun>,
    size: u64,
    pos: u64,
    run_idx: usize,
    /// Read-ahead cache holding whole sectors starting at `buf_lba`.
    buf: Vec<u8>,
    buf_lba: u64,
    buf_len: usize,
}

impl ExtentReader {
    pub(crate) fn new(reader: Arc<Mutex<Box<dyn SectorReader>>>, runs: Vec<FileRun>, size: u64) -> Self {
        Self {
            reader,
            runs,
            size,
            pos: 0,
            run_idx: 0,
            buf: Vec::new(),
            buf_lba: 0,
            buf_len: 0,
        }
    }

    /// Find the run covering `pos` in O(log n).
    fn locate_run(&self, pos: u64) -> usize {
        if self.runs.is_empty() || pos >= self.size {
            return self.runs.len();
        }
        let next = self.runs.partition_point(|r| r.file_offset <= pos);
        next.saturating_sub(1)
    }

    fn sector_count_io(&self) -> io::Result<u64> {
        let guard = self
            .reader
            .lock()
            .map_err(|_| io::Error::other("sector reader lock poisoned"))?;
        Ok(guard.sector_count())
    }
}

fn read_sectors_io(reader: &Arc<Mutex<Box<dyn SectorReader>>>, lba: u64, dst: &mut [u8]) -> io::Result<()> {
    let mut guard = reader
        .lock()
        .map_err(|_| io::Error::other("sector reader lock poisoned"))?;
    guard.read_sectors(lba, dst).map_err(mrr_err_to_io)
}

impl Read for ExtentReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() || self.pos >= self.size {
            return Ok(0);
        }

        // Advance `run_idx` if sequential reading crossed a run boundary.
        while self.run_idx < self.runs.len() {
            let run = self.runs[self.run_idx];
            if self.pos < run.file_offset + run.len {
                break;
            }
            self.run_idx += 1;
        }

        let Some(&run) = self.runs.get(self.run_idx) else {
            return Ok(0);
        };
        if self.pos < run.file_offset {
            self.run_idx = self.locate_run(self.pos);
            return self.read(out);
        }

        let offset_in_run = self.pos - run.file_offset;
        let remain_in_run = (run.len - offset_in_run).min(self.size - self.pos);
        if remain_in_run == 0 {
            return Ok(0);
        }

        // Sparse / unrecorded run: zero-fill without touching the sector reader.
        let Some(run_lba) = run.lba else {
            let n = (out.len() as u64).min(remain_in_run) as usize;
            out[..n].fill(0);
            self.pos += n as u64;
            return Ok(n);
        };

        let sector_idx = offset_in_run / SECTOR as u64;
        let in_sector = (offset_in_run % SECTOR as u64) as usize;
        let target_lba = run_lba
            .checked_add(sector_idx)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "LBA overflow"))?;

        // Fast path 1: target sector is already in our read-ahead buffer.
        if self.buf_len > 0 && target_lba >= self.buf_lba {
            let cached_sectors = (self.buf_len / SECTOR) as u64;
            let delta = target_lba - self.buf_lba;
            if delta < cached_sectors {
                let start = (delta as usize) * SECTOR + in_sector;
                let avail = (self.buf_len - start).min(remain_in_run as usize);
                let n = out.len().min(avail);
                out[..n].copy_from_slice(&self.buf[start..start + n]);
                self.pos += n as u64;
                return Ok(n);
            }
        }

        // Fast path 2: large sector-aligned read directly into caller's slice (zero extra copy).
        if in_sector == 0 && out.len() >= READAHEAD_BYTES && remain_in_run >= READAHEAD_BYTES as u64 {
            let max_whole = (out.len().min(MAX_DIRECT_READ_BYTES) as u64).min(remain_in_run);
            let direct_bytes = ((max_whole / SECTOR as u64) * SECTOR as u64) as usize;
            if direct_bytes >= READAHEAD_BYTES {
                read_sectors_io(&self.reader, target_lba, &mut out[..direct_bytes])?;
                self.pos += direct_bytes as u64;
                return Ok(direct_bytes);
            }
        }

        // Buffered read-ahead path: fill up to 128 KiB from this run starting at `target_lba`.
        let remain_bytes_from_sector = run.len - sector_idx * SECTOR as u64;
        let remain_sectors_in_run = remain_bytes_from_sector.div_ceil(SECTOR as u64);
        let disc_sectors = self.sector_count_io()?;
        if target_lba >= disc_sectors {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("sector {target_lba} past end of disc ({disc_sectors})"),
            ));
        }
        let max_on_disc = disc_sectors - target_lba;
        let to_read_sectors = remain_sectors_in_run
            .min(READAHEAD_SECTORS as u64)
            .min(max_on_disc) as usize;
        if to_read_sectors == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "no sectors available to read"));
        }

        let read_bytes = to_read_sectors * SECTOR;
        if self.buf.len() < read_bytes {
            self.buf.resize(read_bytes, 0);
        }
        // Invalidate cache before reading so a partial failure cannot leave stale data visible.
        self.buf_len = 0;
        read_sectors_io(&self.reader, target_lba, &mut self.buf[..read_bytes])?;
        self.buf_lba = target_lba;
        self.buf_len = read_bytes;

        let avail = (read_bytes - in_sector).min(remain_in_run as usize);
        let n = out.len().min(avail);
        out[..n].copy_from_slice(&self.buf[in_sector..in_sector + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for ExtentReader {
    fn seek(&mut self, style: SeekFrom) -> io::Result<u64> {
        let new_pos: i128 = match style {
            SeekFrom::Start(offset) => i128::from(offset),
            SeekFrom::Current(delta) => i128::from(self.pos) + i128::from(delta),
            SeekFrom::End(delta) => i128::from(self.size) + i128::from(delta),
        };
        if new_pos < 0 || new_pos > i128::from(u64::MAX) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid seek to a negative or overflowing position",
            ));
        }
        self.pos = new_pos as u64;
        self.run_idx = self.locate_run(self.pos);
        Ok(self.pos)
    }
}

/// Reader for small files whose payload is embedded directly in a UDF File Entry.
pub(crate) struct InlineReader {
    data: Vec<u8>,
    pos: usize,
}

impl InlineReader {
    pub(crate) fn new(data: Vec<u8>) -> Self {
        Self { data, pos: 0 }
    }
}

impl Read for InlineReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.data.len() || out.is_empty() {
            return Ok(0);
        }
        let avail = self.data.len() - self.pos;
        let n = out.len().min(avail);
        out[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

impl Seek for InlineReader {
    fn seek(&mut self, style: SeekFrom) -> io::Result<u64> {
        let new_pos: i128 = match style {
            SeekFrom::Start(offset) => i128::from(offset),
            SeekFrom::Current(delta) => i128::from(self.pos as u64) + i128::from(delta),
            SeekFrom::End(delta) => i128::from(self.data.len() as u64) + i128::from(delta),
        };
        if new_pos < 0 || new_pos > i128::from(usize::MAX as u64) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid seek to a negative or overflowing position",
            ));
        }
        self.pos = new_pos as usize;
        Ok(self.pos as u64)
    }
}

fn mrr_err_to_io(err: Error) -> io::Error {
    match err {
        Error::Io(io_err) => io_err,
        other => io::Error::other(other),
    }
}
