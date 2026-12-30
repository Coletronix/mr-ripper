//! Runtime `libdvdcss` loading via `libloading` (public API only).

use crate::DvdScan;
use crate::mpeg::is_css_scrambled;
use libloading::Library;
use mrr_core::{Error, Result, SECTOR, SectorReader};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fs::File;
use std::io::{Seek, SeekFrom};
use std::path::{Path, PathBuf};

const DVDCSS_READ_DECRYPT: c_int = 1 << 0;
const DVDCSS_SEEK_MPEG: c_int = 1 << 0;
const DVDCSS_SEEK_KEY: c_int = 1 << 1;

/// Threshold (in sectors) above which an unconfigured non-sequential seek refreshes the CSS title key.
const AUTO_KEY_JUMP_SECTORS: u64 = 2048;

type DvdCssOpen = unsafe extern "C" fn(*const c_char) -> *mut c_void;
type DvdCssClose = unsafe extern "C" fn(*mut c_void) -> c_int;
type DvdCssSeek = unsafe extern "C" fn(*mut c_void, c_int, c_int) -> c_int;
type DvdCssRead = unsafe extern "C" fn(*mut c_void, *mut c_void, c_int, c_int) -> c_int;
type DvdCssError = unsafe extern "C" fn(*mut c_void) -> *const c_char;

struct CssSymbols {
    open: DvdCssOpen,
    close: DvdCssClose,
    seek: DvdCssSeek,
    read: DvdCssRead,
    error: DvdCssError,
}

/// Platform-appropriate user hint explaining how to install `libdvdcss`.
pub fn css_install_hint() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "Install libdvdcss with Homebrew: `brew install libdvdcss` (or place libdvdcss.2.dylib next to the app)."
    }
    #[cfg(target_os = "windows")]
    {
        "Place libdvdcss-2.dll (or dvdcss.dll) next to the Mr. Ripper executable or on your PATH."
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        "Install libdvdcss (e.g. `libdvd-pkg` on Debian/Ubuntu, `libdvdcss` on Arch/Fedora, or place libdvdcss.so.2 next to the app)."
    }
}

/// Candidate library paths checked in order when loading `libdvdcss`.
pub fn library_candidates() -> Vec<PathBuf> {
    let mut list = Vec::new();
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));

    #[cfg(target_os = "macos")]
    {
        if let Some(dir) = &exe_dir {
            list.push(dir.join("libdvdcss.2.dylib"));
        }
        list.push(PathBuf::from("libdvdcss.2.dylib"));
        list.push(PathBuf::from("/opt/homebrew/lib/libdvdcss.2.dylib"));
        list.push(PathBuf::from("/usr/local/lib/libdvdcss.2.dylib"));
        list.push(PathBuf::from("/opt/local/lib/libdvdcss.2.dylib"));
    }

    #[cfg(target_os = "windows")]
    {
        if let Some(dir) = &exe_dir {
            list.push(dir.join("libdvdcss-2.dll"));
            list.push(dir.join("dvdcss.dll"));
        }
        list.push(PathBuf::from("libdvdcss-2.dll"));
        list.push(PathBuf::from("dvdcss.dll"));
    }

    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        if let Some(dir) = &exe_dir {
            list.push(dir.join("libdvdcss.so.2"));
        }
        list.push(PathBuf::from("libdvdcss.so.2"));
        list.push(PathBuf::from("libdvdcss.so"));
    }

    list
}

fn load_library() -> Result<(Library, CssSymbols)> {
    for candidate in library_candidates() {
        // SAFETY: Loading a dynamic library by well-known name/path and resolving documented C ABI symbols.
        let lib = unsafe { Library::new(&candidate) };
        let Ok(lib) = lib else {
            continue;
        };
        let loaded = unsafe {
            let open = lib.get::<DvdCssOpen>(b"dvdcss_open\0").ok().map(|s| *s);
            let close = lib.get::<DvdCssClose>(b"dvdcss_close\0").ok().map(|s| *s);
            let seek = lib.get::<DvdCssSeek>(b"dvdcss_seek\0").ok().map(|s| *s);
            let read = lib.get::<DvdCssRead>(b"dvdcss_read\0").ok().map(|s| *s);
            let error = lib.get::<DvdCssError>(b"dvdcss_error\0").ok().map(|s| *s);
            match (open, close, seek, read, error) {
                (Some(open), Some(close), Some(seek), Some(read), Some(error)) => {
                    Some(CssSymbols { open, close, seek, read, error })
                }
                _ => None,
            }
        };
        if let Some(syms) = loaded {
            return Ok((lib, syms));
        }
    }

    Err(Error::MissingTool {
        tool: "libdvdcss".to_owned(),
        hint: css_install_hint().to_owned(),
    })
}

/// Returns `true` if `libdvdcss` can be loaded at runtime with its public API symbols.
pub fn css_available() -> bool {
    load_library().is_ok()
}

/// Open a DVD drive or ISO image through `libdvdcss`.
pub fn open_css(device_or_iso: &str) -> Result<CssReader> {
    let (lib, syms) = load_library()?;
    let target = CString::new(device_or_iso)
        .map_err(|_| Error::other("device or ISO path contains an interior NUL byte"))?;

    // SAFETY: `target` is a valid NUL-terminated C string; `syms.open` is `dvdcss_open`.
    let handle = unsafe { (syms.open)(target.as_ptr()) };
    if handle.is_null() {
        return Err(Error::other(format!(
            "libdvdcss failed to open `{device_or_iso}`"
        )));
    }

    let sectors = probe_sector_count(device_or_iso);

    Ok(CssReader {
        handle,
        syms,
        _lib: lib,
        sectors,
        current_lba: None,
        key_lba: None,
        vobs: Vec::new(),
    })
}

/// Sector reader backed by `libdvdcss` loaded at runtime.
pub struct CssReader {
    handle: *mut c_void,
    syms: CssSymbols,
    // Declared after `handle` so `Drop` closes the handle before unloading the library.
    _lib: Library,
    sectors: u64,
    current_lba: Option<u64>,
    key_lba: Option<u64>,
    /// The disc's VOB files in order, when configured.
    vobs: Vec<VobRange>,
}

// SAFETY: `CssReader` owns its `dvdcss_t` handle exclusively and requires `&mut self` for all I/O.
unsafe impl Send for CssReader {}

impl Drop for CssReader {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `self.handle` was returned by `dvdcss_open` and `_lib` is still alive.
            unsafe {
                (self.syms.close)(self.handle);
            }
            self.handle = std::ptr::null_mut();
        }
    }
}

impl CssReader {
    /// Override the sector count when the caller already knows the exact disc capacity (e.g. from
    /// SCSI `READ CAPACITY`), avoiding block-device seek fallbacks that can over- or under-report.
    pub fn set_sector_count(&mut self, sectors: u64) {
        if sectors > 0 {
            self.sectors = sectors;
        }
    }

    /// Tell the reader where the disc's VOB files are, so that it asks for a key where each begins and leaves
    /// everything else alone.
    pub fn configure_from_scan(&mut self, scan: &DvdScan) {
        self.vobs.clone_from(&scan.vob_ranges);
    }

    /// Explicitly seek with `DVDCSS_SEEK_KEY` to acquire/select the CSS title key at `lba`.
    pub fn seek_title_key(&mut self, lba: u64) -> Result<()> {
        self.raw_seek(lba, DVDCSS_SEEK_KEY)?;
        self.key_lba = Some(lba);
        Ok(())
    }

    fn last_error(&self) -> String {
        // SAFETY: `self.handle` is valid; `dvdcss_error` returns a static or handle-owned C string.
        let ptr = unsafe { (self.syms.error)(self.handle) };
        if ptr.is_null() {
            "unknown libdvdcss error".to_owned()
        } else {
            // SAFETY: `ptr` is non-null and NUL-terminated per libdvdcss contract.
            unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned()
        }
    }

    fn raw_seek(&mut self, lba: u64, flags: c_int) -> Result<()> {
        let block = c_int::try_from(lba).map_err(|_| Error::BadSector {
            lba,
            reason: "LBA exceeds libdvdcss 32-bit block range".to_owned(),
        })?;
        // SAFETY: `self.handle` is valid.
        let rc = unsafe { (self.syms.seek)(self.handle, block, flags) };
        if rc < 0 {
            self.current_lba = None;
            return Err(Error::BadSector {
                lba,
                reason: format!("dvdcss_seek failed: {}", self.last_error()),
            });
        }
        self.current_lba = Some(rc as u64);
        Ok(())
    }

    fn raw_read(&mut self, lba: u64, buf: &mut [u8], flags: c_int) -> Result<()> {
        let total_blocks = buf.len() / SECTOR;
        let mut done_blocks = 0usize;

        while done_blocks < total_blocks {
            let chunk = (total_blocks - done_blocks).min(c_int::MAX as usize);
            let dst = buf[done_blocks * SECTOR..].as_mut_ptr().cast::<c_void>();
            // SAFETY: `dst` points to `chunk * SECTOR` writable bytes and `self.handle` is valid.
            let got = unsafe { (self.syms.read)(self.handle, dst, chunk as c_int, flags) };
            if got <= 0 {
                self.current_lba = None;
                return Err(Error::BadSector {
                    lba: lba + done_blocks as u64,
                    reason: format!("dvdcss_read failed: {}", self.last_error()),
                });
            }
            done_blocks += got as usize;
            self.current_lba = Some(lba + done_blocks as u64);
        }

        Ok(())
    }

    /// Reads sectors of one VOB file with its key.
    fn read_vob(&mut self, lba: u64, buf: &mut [u8], key: u64) -> Result<()> {
        if self.key_lba != Some(key)
            && let Err(err) = self.seek_title_key(key)
        {
            // ARccOS/RipGuard discs sometimes put unreadable dummy sectors at sector 0 of a
            // VOB while the playable cells further in are clean: try acquiring the VOB's key
            // directly at `lba`, then cache it under `key` so sector 0 is not retried.
            if lba != key {
                self.seek_title_key(lba)?;
                self.key_lba = Some(key);
            } else {
                return Err(err);
            }
        }
        if self.current_lba != Some(lba) {
            self.raw_seek(lba, DVDCSS_SEEK_MPEG)?;
        }
        self.read_unscrambled(lba, buf)
    }

    /// Reads somewhere on a disc whose files are not known, guessing when a new key is due.
    fn read_anywhere(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
        if self.current_lba != Some(lba) {
            let near = self.current_lba.is_some_and(|now| lba >= now && lba - now <= AUTO_KEY_JUMP_SECTORS);
            if near {
                self.raw_seek(lba, DVDCSS_SEEK_MPEG)?;
            } else {
                self.seek_title_key(lba)?;
            }
        }
        self.read_unscrambled(lba, buf)
    }

    fn read_unscrambled(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
        self.raw_read(lba, buf, DVDCSS_READ_DECRYPT)?;
        // Packs that are still marked as scrambled had no key yet: ask for one right here and read once more.
        let still_scrambled = buf.as_chunks::<SECTOR>().0.iter().any(|s| is_css_scrambled(s));
        if still_scrambled && self.key_lba != Some(lba) {
            self.seek_title_key(lba)?;
            self.raw_read(lba, buf, DVDCSS_READ_DECRYPT)?;
        }
        Ok(())
    }
}

impl SectorReader for CssReader {
    fn sector_count(&self) -> u64 {
        self.sectors
    }

    fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
        if !buf.len().is_multiple_of(SECTOR) {
            return Err(Error::other(
                "read_sectors buffer must be a multiple of 2048 bytes",
            ));
        }
        if buf.is_empty() {
            return Ok(());
        }

        if self.vobs.is_empty() {
            return self.read_anywhere(lba, buf);
        }
        let mut lba = lba;
        let mut rest = buf;
        while !rest.is_empty() {
            let (count, key) = run_at(&self.vobs, lba, (rest.len() / SECTOR) as u64);
            let (now, later) = rest.split_at_mut(count as usize * SECTOR);
            match key {
                Some(key) => self.read_vob(lba, now, key)?,
                None => {
                    if self.current_lba != Some(lba) {
                        self.raw_seek(lba, 0)?;
                    }
                    self.raw_read(lba, now, 0)?;
                }
            }
            lba += count;
            rest = later;
        }
        Ok(())
    }
}

/// A stretch of a VOB file on the disc, and the sector its key is asked for at: the start of the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VobRange {
    pub start: u64,
    pub end: u64,
    pub key: u64,
}

/// How many of the next `count` sectors can be read alike, and with which key. Without one they are not part of a VOB
/// file and must not be unscrambled: libdvdcss looks at a single byte to tell, which says nothing in other files.
fn run_at(vobs: &[VobRange], lba: u64, count: u64) -> (u64, Option<u64>) {
    let after = vobs.partition_point(|r| r.start <= lba);
    let next = vobs.get(after).map_or(u64::MAX, |r| r.start);
    let inside = vobs[..after].last().filter(|r| lba < r.end);
    let end = inside.map_or(next, |r| r.end.min(next));
    (count.min(end - lba), inside.map(|r| r.key))
}

fn probe_sector_count(path: &str) -> u64 {
    if let Ok(meta) = std::fs::metadata(path)
        && meta.len() > 0
    {
        return meta.len() / SECTOR as u64;
    }
    if let Ok(mut f) = File::open(path)
        && let Ok(len) = f.seek(SeekFrom::End(0))
        && len > 0
    {
        return len / SECTOR as u64;
    }
    // Block devices where seek-to-end isn't permitted still allow dvdcss_seek up to i32::MAX.
    u64::from(i32::MAX as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_end_where_files_end() {
        let vob = |start, end, key| VobRange { start, end, key };
        // A menu, right behind it the film in two files, some index files, and the next menu.
        let vobs = [vob(100, 150, 100), vob(150, 900, 150), vob(900, 1000, 900), vob(1010, 1100, 1010)];
        assert_eq!(run_at(&vobs, 0, 128), (100, None));
        assert_eq!(run_at(&vobs, 100, 128), (50, Some(100)), "stops before the film");
        assert_eq!(run_at(&vobs, 150, 128), (128, Some(150)));
        assert_eq!(run_at(&vobs, 990, 128), (10, Some(900)));
        assert_eq!(run_at(&vobs, 1000, 128), (10, None), "index files are left alone");
        assert_eq!(run_at(&vobs, 1099, 5), (1, Some(1010)));
        assert_eq!(run_at(&vobs, 1100, 5), (5, None));
    }

    #[test]
    fn decoy_files_leave_no_holes() {
        let vob = |start, end, key| VobRange { start, end, key };
        let kept = crate::without_overlaps(vec![vob(300, 320, 300), vob(100, 900, 100), vob(850, 950, 850)]);
        assert_eq!(kept, [vob(100, 900, 100), vob(900, 950, 850)]);
    }
}
