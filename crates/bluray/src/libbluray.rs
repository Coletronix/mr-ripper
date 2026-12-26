//! Runtime dynamic binding to the user's installed `libbluray` via `libloading`.
//!
//! No decryption code or key material lives in this crate: `bd_open` is always called with
//! `keyfile_path = NULL` so `libbluray` / `libaacs` uses only the user's own configuration.
//! `bd_get_disc_info` is intentionally skipped because `BLURAY_DISC_INFO` is not ABI-stable
//! across `libbluray` SONAME bumps (`.so.2` / `.so.3` / `.so.4`); encrypted units are detected
//! directly after reading via [`crate::is_encrypted`].

use crate::crypto::{
    ALIGNED_UNIT, ClipSource, ENCRYPTED_IO_SENTINEL, clip_stem, is_encrypted, protected_error,
};
use libloading::Library;
use mrr_core::{Error, Result};
use std::ffi::{CString, OsString, c_char, c_int, c_void};
use std::io::{self, Read};
use std::path::PathBuf;
use std::ptr;
use std::sync::{Arc, Mutex};

const SEEK_SET: i32 = 0;

/// Opaque `BLURAY` handle from `libbluray/bluray.h`.
#[repr(C)]
struct BlurayOpaque {
    _private: [u8; 0],
}

/// `struct bd_file_s` (`BD_FILE_H`) from `libbluray/filesystem.h` (stable layout since 0.2).
#[repr(C)]
struct BdFileH {
    internal: *mut c_void,
    close: Option<unsafe extern "C" fn(*mut BdFileH)>,
    seek: Option<unsafe extern "C" fn(*mut BdFileH, i64, i32) -> i64>,
    tell: Option<unsafe extern "C" fn(*mut BdFileH) -> i64>,
    eof: Option<unsafe extern "C" fn(*mut BdFileH) -> i32>,
    read: Option<unsafe extern "C" fn(*mut BdFileH, *mut u8, i64) -> i64>,
    write: Option<unsafe extern "C" fn(*mut BdFileH, *const u8, i64) -> i64>,
}

type BdOpenFn = unsafe extern "C" fn(*const c_char, *const c_char) -> *mut BlurayOpaque;
type BdCloseFn = unsafe extern "C" fn(*mut BlurayOpaque);
type BdGetVersionFn = unsafe extern "C" fn(*mut c_int, *mut c_int, *mut c_int);
type BdOpenFileDecFn = unsafe extern "C" fn(*mut BlurayOpaque, *const c_char) -> *mut BdFileH;

struct LibBlurayApi {
    // Keep the loaded shared library alive for the lifetime of all function pointers.
    _lib: Library,
    bd_open: BdOpenFn,
    bd_close: BdCloseFn,
    bd_get_version: Option<BdGetVersionFn>,
    bd_open_file_dec: Option<BdOpenFileDecFn>,
}

impl LibBlurayApi {
    fn load() -> Result<Self> {
        let mut last_err = None;
        for candidate in library_candidates() {
            // SAFETY: Loading a dynamic library by standard OS name or known path.
            match unsafe { Library::new(&candidate) } {
                Ok(lib) => {
                    // SAFETY: Signatures verified against `libbluray/bluray.h` (1.0 - 1.5.x).
                    let bd_open: BdOpenFn = match unsafe { lib.get(b"bd_open\0") } {
                        Ok(sym) => *sym,
                        Err(e) => {
                            last_err = Some(e.to_string());
                            continue;
                        }
                    };
                    let bd_close: BdCloseFn = match unsafe { lib.get(b"bd_close\0") } {
                        Ok(sym) => *sym,
                        Err(e) => {
                            last_err = Some(e.to_string());
                            continue;
                        }
                    };
                    let bd_get_version: Option<BdGetVersionFn> =
                        unsafe { lib.get(b"bd_get_version\0") }.ok().map(|s| *s);
                    let bd_open_file_dec: Option<BdOpenFileDecFn> =
                        unsafe { lib.get(b"bd_open_file_dec\0") }.ok().map(|s| *s);

                    return Ok(Self {
                        _lib: lib,
                        bd_open,
                        bd_close,
                        bd_get_version,
                        bd_open_file_dec,
                    });
                }
                Err(e) => {
                    last_err = Some(e.to_string());
                }
            }
        }

        let detail = last_err
            .map(|e| format!("({e})"))
            .unwrap_or_default();
        Err(Error::MissingTool {
            tool: "libbluray".to_owned(),
            hint: format!(
                "Install libbluray (with libaacs configured) or MakeMKV to read encrypted Blu-rays {detail}"
            )
            .trim()
            .to_owned(),
        })
    }

    fn version(&self) -> Option<(i32, i32, i32)> {
        let f = self.bd_get_version?;
        let (mut major, mut minor, mut micro) = (0, 0, 0);
        // SAFETY: `bd_get_version` writes three `int`s to valid non-null pointers.
        unsafe { f(&mut major, &mut minor, &mut micro) };
        Some((major, minor, micro))
    }
}

/// Platform library names and search paths, checking next to the executable first.
fn library_candidates() -> Vec<OsString> {
    #[cfg(target_os = "macos")]
    const NAMES: &[&str] = &[
        "libbluray.4.dylib",
        "libbluray.3.dylib",
        "libbluray.2.dylib",
        "libbluray.dylib",
    ];
    #[cfg(target_os = "windows")]
    const NAMES: &[&str] = &[
        "libbluray-4.dll",
        "libbluray-3.dll",
        "libbluray-2.dll",
        "libbluray.dll",
        "bluray.dll",
    ];
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    const NAMES: &[&str] = &[
        "libbluray.so.4",
        "libbluray.so.3",
        "libbluray.so.2",
        "libbluray.so",
    ];

    let mut paths: Vec<OsString> = Vec::new();

    // 1. Next to the running executable (bundled/portable builds).
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        for name in NAMES {
            let candidate = dir.join(name);
            if candidate.exists() {
                paths.push(candidate.into_os_string());
            }
        }
    }

    // 2. Standard system loader search paths.
    for name in NAMES {
        paths.push(OsString::from(name));
    }

    // 3. Well-known Homebrew locations on macOS.
    #[cfg(target_os = "macos")]
    {
        for dir in ["/opt/homebrew/lib", "/usr/local/lib"] {
            for name in NAMES {
                let candidate = PathBuf::from(dir).join(name);
                if candidate.exists() {
                    paths.push(candidate.into_os_string());
                }
            }
        }
    }

    // Keep unused import clean on non-macOS targets.
    let _ = PathBuf::new();

    paths
}

struct BdHandle {
    api: LibBlurayApi,
    /// Serializes access to the `BLURAY*` handle (libbluray documents that concurrent VFS calls
    /// on the same handle are unsafe).
    ptr: Mutex<*mut BlurayOpaque>,
}

// SAFETY: Access to the raw `BLURAY*` pointer is serialized by `Mutex`, and `Library` is safe to
// hold across threads once symbols are resolved.
unsafe impl Send for BdHandle {}
unsafe impl Sync for BdHandle {}

impl Drop for BdHandle {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.ptr.lock()
            && !guard.is_null()
        {
            // SAFETY: `guard` was returned by `bd_open` and is closed once here.
            unsafe { (self.api.bd_close)(*guard) };
            *guard = ptr::null_mut();
        }
    }
}

/// Clip source backed by the user's installed `libbluray` (`bd_open` + `bd_open_file_dec`).
pub struct LibBlurayClips {
    handle: Arc<BdHandle>,
    version: Option<(i32, i32, i32)>,
}

impl LibBlurayClips {
    /// Runtime `libbluray` `(major, minor, micro)` version if `bd_get_version` was available.
    pub fn version(&self) -> Option<(i32, i32, i32)> {
        self.version
    }
}

/// Check whether a usable `libbluray` shared library with `bd_open_file_dec` is installed.
pub fn libbluray_available() -> bool {
    LibBlurayApi::load()
        .map(|api| api.bd_open_file_dec.is_some())
        .unwrap_or(false)
}

/// Open a Blu-ray disc, ISO image, or folder through the user's installed `libbluray`.
pub fn open_libbluray(device_or_path: &str) -> Result<LibBlurayClips> {
    let api = LibBlurayApi::load()?;
    if api.bd_open_file_dec.is_none() {
        return Err(Error::MissingTool {
            tool: "libbluray".to_owned(),
            hint: "Installed libbluray does not export bd_open_file_dec (requires libbluray >= 1.0). Update libbluray or install MakeMKV.".to_owned(),
        });
    }

    let c_path = CString::new(device_or_path)
        .map_err(|_| Error::other("Blu-ray path contains an interior NUL byte"))?;
    let version = api.version();

    // Pass NULL for `keyfile_path` so libbluray uses the user's own libaacs configuration.
    // SAFETY: `c_path` is a valid NUL-terminated C string; `NULL` is documented as valid.
    let bd = unsafe { (api.bd_open)(c_path.as_ptr(), ptr::null()) };
    if bd.is_null() {
        return Err(Error::other(format!(
            "libbluray could not open {device_or_path:?}"
        )));
    }

    Ok(LibBlurayClips {
        handle: Arc::new(BdHandle {
            api,
            ptr: Mutex::new(bd),
        }),
        version,
    })
}

impl ClipSource for LibBlurayClips {
    fn open_clip(&mut self, name: &str) -> Result<Box<dyn Read + Send>> {
        self.open_clip_at(name, 0)
    }

    fn open_clip_at(&mut self, name: &str, byte_offset: u64) -> Result<Box<dyn Read + Send>> {
        let stem = clip_stem(name);
        let rel_path = format!("BDMV/STREAM/{stem}.m2ts");
        let c_rel = CString::new(rel_path.as_str())
            .map_err(|_| Error::other("clip name contains a NUL byte"))?;

        let open_dec = self.handle.api.bd_open_file_dec.ok_or_else(|| {
            Error::MissingTool {
                tool: "libbluray".to_owned(),
                hint: "Installed libbluray is missing bd_open_file_dec".to_owned(),
            }
        })?;

        let file_ptr = {
            let guard = self
                .handle
                .ptr
                .lock()
                .map_err(|_| Error::other("libbluray lock poisoned"))?;
            if guard.is_null() {
                return Err(Error::other("libbluray handle is closed"));
            }
            // SAFETY: `guard` is a live `BLURAY*` and `c_rel` is a valid NUL-terminated path.
            unsafe { open_dec(*guard, c_rel.as_ptr()) }
        };

        if file_ptr.is_null() {
            return Err(protected_error(
                format!("Blu-ray clip {stem}"),
                Some("libbluray could not open or decrypt the clip"),
            ));
        }

        let mut reader = LibBlurayFile {
            _handle: Arc::clone(&self.handle),
            file: file_ptr,
            unit: [0u8; ALIGNED_UNIT],
            unit_len: 0,
            unit_pos: 0,
            eof: false,
        };

        // `bd_open_file_dec` requires seeks aligned to N * 6144 bytes.
        let unit_offset = (byte_offset / ALIGNED_UNIT as u64) * ALIGNED_UNIT as u64;
        let skip_in_unit = (byte_offset - unit_offset) as usize;
        if unit_offset > 0 {
            reader.seek_aligned(unit_offset)?;
        }

        // Eagerly read and verify the first aligned unit so encrypted content fails immediately
        // with `Error::Protected`.
        if !reader.fill_unit().map_err(|e| {
            if e.to_string().contains(ENCRYPTED_IO_SENTINEL) {
                protected_error(
                    format!("Blu-ray clip {stem}"),
                    Some("Stream remained encrypted after libbluray read"),
                )
            } else {
                Error::Io(e)
            }
        })? {
            return Ok(Box::new(reader));
        }
        reader.unit_pos = skip_in_unit.min(reader.unit_len);
        Ok(Box::new(reader))
    }
}

/// `Read` adapter over `BD_FILE_H*` that always reads in strict 6144-byte aligned units as
/// required by `bd_open_file_dec`.
struct LibBlurayFile {
    _handle: Arc<BdHandle>,
    file: *mut BdFileH,
    unit: [u8; ALIGNED_UNIT],
    unit_len: usize,
    unit_pos: usize,
    eof: bool,
}

// SAFETY: `LibBlurayFile` owns `file` exclusively and holds an `Arc<BdHandle>` keeping the
// library and `BLURAY*` alive until `Drop` closes `file`.
unsafe impl Send for LibBlurayFile {}

impl LibBlurayFile {
    fn seek_aligned(&mut self, aligned_offset: u64) -> Result<()> {
        // SAFETY: `self.file` is non-null and valid until `Drop`.
        let seek_fn = unsafe { (*self.file).seek };
        if let Some(seek) = seek_fn {
            let offset = i64::try_from(aligned_offset)
                .map_err(|_| Error::other("seek offset exceeds i64"))?;
            let res = unsafe { seek(self.file, offset, SEEK_SET) };
            if res < 0 {
                return Err(Error::other(format!(
                    "libbluray seek to {aligned_offset} failed"
                )));
            }
            Ok(())
        } else {
            Err(Error::other("libbluray BD_FILE_H has no seek callback"))
        }
    }

    /// Read the next 6144-byte aligned unit from `BD_FILE_H`. Returns `Ok(false)` on EOF.
    fn fill_unit(&mut self) -> io::Result<bool> {
        if self.eof {
            return Ok(false);
        }
        // SAFETY: `self.file` is non-null and valid until `Drop`.
        let read_fn = unsafe { (*self.file).read }
            .ok_or_else(|| io::Error::other("libbluray BD_FILE_H has no read callback"))?;

        // Read in exact 6144-byte requests as required by `bd_open_file_dec`.
        let mut filled = 0usize;
        while filled < ALIGNED_UNIT {
            let remaining = (ALIGNED_UNIT - filled) as i64;
            let got = unsafe {
                read_fn(
                    self.file,
                    self.unit.as_mut_ptr().add(filled),
                    remaining,
                )
            };
            if got < 0 {
                return Err(io::Error::other("libbluray read error"));
            }
            if got == 0 {
                self.eof = true;
                break;
            }
            filled += got as usize;
        }

        self.unit_len = filled;
        self.unit_pos = 0;
        if filled == 0 {
            return Ok(false);
        }

        if is_encrypted(&self.unit[..filled]) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                ENCRYPTED_IO_SENTINEL,
            ));
        }
        Ok(true)
    }
}

impl Read for LibBlurayFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.unit_pos >= self.unit_len && !self.fill_unit()? {
            return Ok(0);
        }
        let avail = &self.unit[self.unit_pos..self.unit_len];
        let n = avail.len().min(buf.len());
        buf[..n].copy_from_slice(&avail[..n]);
        self.unit_pos += n;
        Ok(n)
    }
}

impl Drop for LibBlurayFile {
    fn drop(&mut self) {
        if !self.file.is_null() {
            // SAFETY: `self.file` was returned by `bd_open_file_dec` and is closed once here.
            unsafe {
                if let Some(close) = (*self.file).close {
                    close(self.file);
                }
            }
            self.file = ptr::null_mut();
        }
    }
}
