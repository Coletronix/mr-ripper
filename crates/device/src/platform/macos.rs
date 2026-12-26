//! macOS optical drive backend: IOKit enumeration, `/dev/rdiskN` raw reads and BSD optical
//! ioctls (`DKIOCCDREAD`, `DKIOCCDREADTOC`, `DKIOCCDREADISRC`, `DKIOCCDREADMCN`,
//! `DKIOCDVDREADSTRUCTURE`, `DKIOCBDREADSTRUCTURE`), and `drutil` / `DKIOCEJECT` for tray control.

use crate::scsi::parse::{
    clean_subchannel_code, deinterleave_cdda_c2, parse_bd_aacs_mkb_present, parse_dvd_copyright,
    parse_toc_format0, parse_toc_format2, parse_toc_format5,
};
use crate::types::{BdProfile, DriveInfo, DvdProfile, MediaProfile, MediaState};
use mrr_core::{C2_BYTES, CD_SECTOR, CdAudio, CdDrive, Error, Result, SECTOR, SectorReader, Toc};
use std::ffi::{CStr, CString, c_char, c_int, c_ulong, c_void};
use std::io;
use std::mem::size_of;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::process::Command;
use std::ptr::{null, null_mut};

// Darwin `<sys/ioccom.h>` encoding helpers.
const IOC_VOID: c_ulong = 0x2000_0000;
const IOC_OUT: c_ulong = 0x4000_0000;
const IOC_IN: c_ulong = 0x8000_0000;
const IOC_INOUT: c_ulong = IOC_IN | IOC_OUT;

const fn darwin_io(group: u8, num: u8) -> c_ulong {
    IOC_VOID | ((group as c_ulong) << 8) | (num as c_ulong)
}
const fn darwin_ior<T>(group: u8, num: u8) -> c_ulong {
    IOC_OUT | (((size_of::<T>() as c_ulong) & 0x1fff) << 16) | ((group as c_ulong) << 8) | (num as c_ulong)
}
const fn darwin_iow<T>(group: u8, num: u8) -> c_ulong {
    IOC_IN | (((size_of::<T>() as c_ulong) & 0x1fff) << 16) | ((group as c_ulong) << 8) | (num as c_ulong)
}
const fn darwin_iowr<T>(group: u8, num: u8) -> c_ulong {
    IOC_INOUT | (((size_of::<T>() as c_ulong) & 0x1fff) << 16) | ((group as c_ulong) << 8) | (num as c_ulong)
}

// `<sys/disk.h>` ioctls.
const DKIOCEJECT: c_ulong = darwin_io(b'd', 21);
const DKIOCGETBLOCKSIZE: c_ulong = darwin_ior::<u32>(b'd', 24);
const DKIOCGETBLOCKCOUNT: c_ulong = darwin_ior::<u64>(b'd', 25);

// `<IOKit/storage/IOCDMediaBSDClient.h>` structures and ioctls.
const CD_SECTOR_TYPE_CDDA: u8 = 0x01;
const CD_SECTOR_AREA_USER: u8 = 0x10;
const CD_SECTOR_AREA_ERROR_FLAGS: u8 = 0x02;

#[repr(C)]
struct DkCdRead {
    offset: u64,
    sector_area: u8,
    sector_type: u8,
    reserved0080: [u8; 6],
    buffer_length: u32,
    buffer: *mut c_void,
}

#[repr(C)]
struct DkCdReadIsrc {
    reserved0000: u8,
    track: u8,
    reserved0016: [u8; 2],
    buffer: *mut [u8; 13],
}

#[repr(C)]
struct DkCdReadMcn {
    reserved0000: [u8; 4],
    buffer: *mut [u8; 14],
}

#[repr(C)]
struct DkCdReadToc {
    format: u8,
    format_as_time: u8,
    reserved0016: [u8; 5],
    address: u8,
    reserved0064: [u8; 2],
    buffer_length: u16,
    reserved0096: [u8; 4],
    buffer: *mut c_void,
}

const DKIOCCDREAD: c_ulong = darwin_iowr::<DkCdRead>(b'd', 24);
const DKIOCCDREADISRC: c_ulong = darwin_iowr::<DkCdReadIsrc>(b'd', 25);
const DKIOCCDREADMCN: c_ulong = darwin_iowr::<DkCdReadMcn>(b'd', 26);
const DKIOCCDSETSPEED: c_ulong = darwin_iow::<u16>(b'd', 96);
const DKIOCCDREADTOC: c_ulong = darwin_iowr::<DkCdReadToc>(b'd', 100);

// `<IOKit/storage/IODVDMediaBSDClient.h>` and `<IOKit/storage/IOBDMediaBSDClient.h>`.
#[repr(C)]
struct DkReadStructure {
    format: u8,
    reserved0008: [u8; 3],
    address: u32,
    grant_id: u8,
    layer: u8,
    reserved0080: [u8; 2],
    buffer_length: u16,
    reserved0112: [u8; 2],
    buffer: *mut c_void,
}

const DKIOCDVDREADSTRUCTURE: c_ulong = darwin_iow::<DkReadStructure>(b'd', 128);
const DKIOCDVDSETSPEED: c_ulong = darwin_iow::<u16>(b'd', 135);
const DKIOCBDREADSTRUCTURE: c_ulong = darwin_iow::<DkReadStructure>(b'd', 164);
const DKIOCBDSETSPEED: c_ulong = darwin_iow::<u16>(b'd', 165);

#[cfg(target_pointer_width = "64")]
const _: () = {
    use std::mem::offset_of;
    assert!(size_of::<DkCdRead>() == 32);
    assert!(offset_of!(DkCdRead, buffer_length) == 16);
    assert!(offset_of!(DkCdRead, buffer) == 24);
    assert!(size_of::<DkCdReadToc>() == 24);
    assert!(offset_of!(DkCdReadToc, buffer_length) == 10);
    assert!(offset_of!(DkCdReadToc, buffer) == 16);
    assert!(size_of::<DkCdReadIsrc>() == 16);
    assert!(offset_of!(DkCdReadIsrc, track) == 1);
    assert!(offset_of!(DkCdReadIsrc, buffer) == 8);
    assert!(size_of::<DkCdReadMcn>() == 16);
    assert!(offset_of!(DkCdReadMcn, buffer) == 8);
    assert!(size_of::<DkReadStructure>() == 24);
    assert!(offset_of!(DkReadStructure, address) == 4);
    assert!(offset_of!(DkReadStructure, layer) == 9);
    assert!(offset_of!(DkReadStructure, buffer_length) == 12);
    assert!(offset_of!(DkReadStructure, buffer) == 16);
};

const READ_CHUNK_BYTES: usize = 64 * 1024;
const SECTOR_RETRIES: usize = 3;

// Minimal pure-Rust CoreFoundation & IOKit FFI declarations (no C compilation).
type CFTypeRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CFMutableDictionaryRef = *mut c_void;
type CFStringRef = *const c_void;
type CFAllocatorRef = *const c_void;
type CFIndex = isize;
type CFStringEncoding = u32;
type MachPort = u32;
type KernReturn = i32;
type IoObject = u32;
type IoIterator = IoObject;
type IoRegistryEntry = IoObject;

const K_CF_STRING_ENCODING_UTF8: CFStringEncoding = 0x0800_0100;
const K_IO_SERVICE_PLANE: *const c_char = c"IOService".as_ptr();
const K_IO_REGISTRY_ITERATE_RECURSIVELY: u32 = 0x0000_0001;
const K_IO_REGISTRY_ITERATE_PARENTS: u32 = 0x0000_0002;
const KERN_SUCCESS: KernReturn = 0;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: CFTypeRef);
    fn CFGetTypeID(cf: CFTypeRef) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFDictionaryGetTypeID() -> usize;
    fn CFStringCreateWithCString(
        alloc: CFAllocatorRef,
        c_str: *const c_char,
        encoding: CFStringEncoding,
    ) -> CFStringRef;
    fn CFStringGetCString(
        the_string: CFStringRef,
        buffer: *mut c_char,
        buffer_size: CFIndex,
        encoding: CFStringEncoding,
    ) -> u8;
    fn CFDictionaryGetValue(the_dict: CFDictionaryRef, key: *const c_void) -> *const c_void;
}

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOServiceMatching(name: *const c_char) -> CFMutableDictionaryRef;
    fn IOServiceGetMatchingServices(
        main_port: MachPort,
        matching: CFDictionaryRef,
        existing: *mut IoIterator,
    ) -> KernReturn;
    fn IOIteratorNext(iterator: IoIterator) -> IoObject;
    fn IOObjectRelease(object: IoObject) -> KernReturn;
    fn IOObjectConformsTo(object: IoObject, class_name: *const c_char) -> u32;
    fn IORegistryEntryCreateIterator(
        entry: IoRegistryEntry,
        plane: *const c_char,
        options: u32,
        iterator: *mut IoIterator,
    ) -> KernReturn;
    fn IORegistryEntryCreateCFProperty(
        entry: IoRegistryEntry,
        key: CFStringRef,
        allocator: CFAllocatorRef,
        options: u32,
    ) -> CFTypeRef;
}

struct IoGuard(IoObject);
impl Drop for IoGuard {
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe {
                IOObjectRelease(self.0);
            }
        }
    }
}

struct CfGuard(CFTypeRef);
impl Drop for CfGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CFRelease(self.0);
            }
        }
    }
}

/// Platform drive wrapper on macOS.
pub struct PlatformDrive {
    info: DriveInfo,
    raw_path: String,
    fd: Option<OwnedFd>,
    sector_count: u64,
    c2_supported: Option<bool>,
}

impl PlatformDrive {
    pub fn open(path: &str) -> Result<Self> {
        let bsd_path = normalize_bsd_path(path);
        let raw_path = to_raw_disk_path(&bsd_path);

        // Look up IOKit metadata if the drive is present.
        let info = list_drives()
            .ok()
            .and_then(|list| {
                list.into_iter().find(|d| d.path == bsd_path || to_raw_disk_path(&d.path) == raw_path)
            })
            .unwrap_or_else(|| DriveInfo {
                path: bsd_path.clone(),
                mount_point: find_mount_for_bsd(&bsd_path),
                ..Default::default()
            });

        let mut drive = Self {
            info,
            raw_path,
            fd: None,
            sector_count: 0,
            c2_supported: None,
        };

        // Opening with an empty tray succeeds (raw device node only appears once media is inserted).
        let _ = drive.ensure_open_if_present()?;
        if drive.fd.is_some() {
            let _ = drive.refresh_capacity();
        }
        Ok(drive)
    }

    fn ensure_open_if_present(&mut self) -> Result<bool> {
        if self.fd.is_some() {
            return Ok(true);
        }
        if !self.raw_path.starts_with("/dev/") {
            return Ok(false);
        }
        let c_path = CString::new(self.raw_path.as_str())
            .map_err(|_| Error::other(format!("invalid device path: {}", self.raw_path)))?;
        let raw_fd = unsafe {
            libc::open(c_path.as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC)
        };
        if raw_fd < 0 {
            let err = io::Error::last_os_error();
            return match err.raw_os_error() {
                Some(libc::ENOENT | libc::ENXIO) => Ok(false),
                Some(libc::EACCES | libc::EPERM) => Err(permission_denied_error(&self.raw_path)),
                _ => Err(Error::Io(err)),
            };
        }
        // SAFETY: `raw_fd >= 0` was returned by `libc::open`.
        self.fd = Some(unsafe { OwnedFd::from_raw_fd(raw_fd) });
        Ok(true)
    }

    fn require_fd(&mut self) -> Result<c_int> {
        if !self.ensure_open_if_present()? {
            return Err(Error::NoDisc);
        }
        Ok(self.fd.as_ref().expect("fd opened").as_raw_fd())
    }

    fn refresh_capacity(&mut self) -> Result<u64> {
        let fd = self.require_fd()?;
        let mut block_count: u64 = 0;
        let mut block_size: u32 = 0;
        let rc_cnt = unsafe { libc::ioctl(fd, DKIOCGETBLOCKCOUNT, &mut block_count) };
        let rc_sz = unsafe { libc::ioctl(fd, DKIOCGETBLOCKSIZE, &mut block_size) };
        if rc_cnt < 0 || rc_sz < 0 {
            let err = io::Error::last_os_error();
            return Err(Error::Io(err));
        }
        let total_bytes = block_count.saturating_mul(u64::from(block_size));
        self.sector_count = total_bytes / (SECTOR as u64);
        Ok(self.sector_count)
    }

    pub fn info(&self) -> &DriveInfo {
        &self.info
    }

    pub fn media_state(&mut self) -> Result<MediaState> {
        if !self.ensure_open_if_present()? {
            self.sector_count = 0;
            return Ok(MediaState::NoDisc);
        }
        if self.refresh_capacity().is_ok() {
            Ok(MediaState::Ready)
        } else {
            self.fd = None;
            self.sector_count = 0;
            Ok(MediaState::NoDisc)
        }
    }

    pub fn profile(&mut self) -> Result<MediaProfile> {
        let Some(bsd_name) = self.info.path.strip_prefix("/dev/") else {
            return Ok(MediaProfile::None);
        };
        Ok(query_iokit_media_profile(bsd_name))
    }

    pub fn eject(&mut self) -> Result<()> {
        if let Some(fd) = self.fd.take() {
            let rc = unsafe { libc::ioctl(fd.as_raw_fd(), DKIOCEJECT, 0) };
            if rc == 0 {
                self.sector_count = 0;
                return Ok(());
            }
        }
        let status = Command::new("drutil").args(["tray", "eject"]).status()?;
        if status.success() {
            self.sector_count = 0;
            Ok(())
        } else {
            Err(Error::other(format!("drutil tray eject failed with status {status}")))
        }
    }

    pub fn close_tray(&mut self) -> Result<()> {
        let status = Command::new("drutil").args(["tray", "close"]).status()?;
        if status.success() {
            Ok(())
        } else {
            Err(Error::other(format!("drutil tray close failed with status {status}")))
        }
    }

    pub fn lock_tray(&mut self, _locked: bool) -> Result<()> {
        Err(Error::other("tray locking is not supported via macOS BSD disk ioctls"))
    }

    pub fn set_speed_kbps(&mut self, kbps: Option<u32>) -> Result<()> {
        let fd = self.require_fd()?;
        let speed: u16 = match kbps {
            None => 0xFFFF,
            Some(rate) => rate.clamp(1, u32::from(u16::MAX)) as u16,
        };
        let profile = self.profile()?;
        let req = if profile.is_bd() {
            DKIOCBDSETSPEED
        } else if profile.is_dvd() {
            DKIOCDVDSETSPEED
        } else {
            DKIOCCDSETSPEED
        };
        let rc = unsafe { libc::ioctl(fd, req, &speed) };
        if rc < 0 {
            Err(Error::Io(io::Error::last_os_error()))
        } else {
            Ok(())
        }
    }

    pub fn dvd_has_css(&mut self) -> Result<Option<bool>> {
        let profile = self.profile()?;
        if !profile.is_dvd() {
            return Ok(None);
        }
        let fd = self.require_fd()?;
        let mut buf = [0u8; 8];
        let mut req = DkReadStructure {
            format: 0x01,
            reserved0008: [0; 3],
            address: 0,
            grant_id: 0,
            layer: 0,
            reserved0080: [0; 2],
            buffer_length: buf.len() as u16,
            reserved0112: [0; 2],
            buffer: buf.as_mut_ptr().cast::<c_void>(),
        };
        let rc = unsafe { libc::ioctl(fd, DKIOCDVDREADSTRUCTURE, &mut req) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if matches!(err.raw_os_error(), Some(libc::EINVAL | libc::ENOTSUP)) {
                return Ok(Some(false));
            }
            return Err(Error::Io(err));
        }
        let info = parse_dvd_copyright(&buf)?;
        Ok(Some(info.has_css()))
    }

    pub fn blu_ray_has_aacs(&mut self) -> Result<Option<bool>> {
        let profile = self.profile()?;
        if !profile.is_bd() {
            return Ok(None);
        }
        let fd = self.require_fd()?;
        let mut buf = [0u8; 64];
        let mut req = DkReadStructure {
            format: 0x83,
            reserved0008: [0; 3],
            address: 0,
            grant_id: 0,
            layer: 0,
            reserved0080: [0; 2],
            buffer_length: buf.len() as u16,
            reserved0112: [0; 2],
            buffer: buf.as_mut_ptr().cast::<c_void>(),
        };
        let rc = unsafe { libc::ioctl(fd, DKIOCBDREADSTRUCTURE, &mut req) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if matches!(err.raw_os_error(), Some(libc::EINVAL | libc::ENOTSUP)) {
                return Ok(Some(false));
            }
            return Err(Error::Io(err));
        }
        Ok(Some(parse_bd_aacs_mkb_present(&buf)?))
    }

    fn read_toc_ioctl(&mut self, format: u8, as_time: bool, address: u8) -> Result<Vec<u8>> {
        let fd = self.require_fd()?;
        let mut buf = vec![0u8; 8192];
        let mut req = DkCdReadToc {
            format,
            format_as_time: u8::from(as_time),
            reserved0016: [0; 5],
            address,
            reserved0064: [0; 2],
            buffer_length: buf.len() as u16,
            reserved0096: [0; 4],
            buffer: buf.as_mut_ptr().cast::<c_void>(),
        };
        let rc = unsafe { libc::ioctl(fd, DKIOCCDREADTOC, &mut req) };
        if rc < 0 {
            return Err(Error::Io(io::Error::last_os_error()));
        }
        let actual = usize::from(req.buffer_length).min(buf.len());
        buf.truncate(actual);
        Ok(buf)
    }
}

impl SectorReader for PlatformDrive {
    fn sector_count(&self) -> u64 {
        self.sector_count
    }

    fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
        if !buf.len().is_multiple_of(SECTOR) {
            return Err(Error::other(format!(
                "buffer size {} is not a multiple of sector size {}",
                buf.len(),
                SECTOR
            )));
        }
        if buf.is_empty() {
            return Ok(());
        }
        let fd = self.require_fd()?;
        if self.sector_count == 0 {
            let _ = self.refresh_capacity();
        }
        let count = (buf.len() / SECTOR) as u64;
        if self.sector_count == 0 {
            return Err(Error::NoDisc);
        }
        if lba.checked_add(count).is_none_or(|end| end > self.sector_count) {
            return Err(Error::other(format!(
                "read of {count} sector(s) at LBA {lba} exceeds disc capacity ({})",
                self.sector_count
            )));
        }

        let mut offset = 0usize;
        let mut cur_lba = lba;
        while offset < buf.len() {
            let chunk = (buf.len() - offset).min(READ_CHUNK_BYTES);
            let byte_off = (cur_lba * (SECTOR as u64)) as libc::off_t;
            let got = unsafe {
                libc::pread(fd, buf[offset..offset + chunk].as_mut_ptr().cast::<c_void>(), chunk, byte_off)
            };
            if got as usize != chunk {
                let sectors_in_chunk = (chunk / SECTOR) as u64;
                for i in 0..sectors_in_chunk {
                    let s_lba = cur_lba + i;
                    let s_off = offset + (i as usize) * SECTOR;
                    let mut last_err = String::new();
                    let mut ok = false;
                    for _ in 0..=SECTOR_RETRIES {
                        let s_byte_off = (s_lba * (SECTOR as u64)) as libc::off_t;
                        let r = unsafe {
                            libc::pread(
                                fd,
                                buf[s_off..s_off + SECTOR].as_mut_ptr().cast::<c_void>(),
                                SECTOR,
                                s_byte_off,
                            )
                        };
                        if r as usize == SECTOR {
                            ok = true;
                            break;
                        }
                        last_err = if r < 0 {
                            io::Error::last_os_error().to_string()
                        } else {
                            format!("short read ({r} of {SECTOR} bytes)")
                        };
                    }
                    if !ok {
                        return Err(Error::BadSector { lba: s_lba, reason: last_err });
                    }
                }
            }
            offset += chunk;
            cur_lba += (chunk / SECTOR) as u64;
        }
        Ok(())
    }
}

impl CdDrive for PlatformDrive {
    fn model(&self) -> (String, String) {
        (self.info.vendor.clone(), self.info.model.clone())
    }

    fn toc(&mut self) -> Result<Toc> {
        if let Ok(raw) = self.read_toc_ioctl(2, true, 1)
            && let Ok(toc) = parse_toc_format2(&raw)
        {
            return Ok(toc);
        }
        let raw = self.read_toc_ioctl(0, false, 0)?;
        parse_toc_format0(&raw)
    }

    fn supports_c2(&mut self) -> bool {
        if let Some(cached) = self.c2_supported {
            return cached;
        }
        // Probe a single sector at LBA 0 with error flags requested; cache the result.
        let supported = self.read_audio_raw(0, 1, true).is_ok();
        self.c2_supported = Some(supported);
        supported
    }

    fn read_audio(&mut self, lba: i32, count: u32, c2: bool) -> Result<CdAudio> {
        if count == 0 {
            return Ok(CdAudio { pcm: Vec::new(), c2: if c2 { Some(Vec::new()) } else { None } });
        }
        if lba < 0 {
            return Err(Error::other(
                "negative LBA overread is not supported by macOS DKIOCCDREAD (unsigned offset)",
            ));
        }
        let use_c2 = c2 && self.supports_c2();
        self.read_audio_raw(lba as u32, count, use_c2)
    }

    fn cd_text(&mut self) -> Result<Option<Vec<u8>>> {
        match self.read_toc_ioctl(5, false, 0) {
            Ok(raw) => parse_toc_format5(&raw),
            Err(_) => Ok(None),
        }
    }

    fn isrc(&mut self, track: u8) -> Result<Option<String>> {
        let fd = self.require_fd()?;
        let mut buf = [0u8; 13];
        let mut req = DkCdReadIsrc {
            reserved0000: 0,
            track,
            reserved0016: [0; 2],
            buffer: &raw mut buf,
        };
        let rc = unsafe { libc::ioctl(fd, DKIOCCDREADISRC, &mut req) };
        if rc < 0 {
            return Ok(None);
        }
        Ok(clean_subchannel_code(&buf))
    }

    fn catalog_number(&mut self) -> Result<Option<String>> {
        let fd = self.require_fd()?;
        let mut buf = [0u8; 14];
        let mut req = DkCdReadMcn { reserved0000: [0; 4], buffer: &raw mut buf };
        let rc = unsafe { libc::ioctl(fd, DKIOCCDREADMCN, &mut req) };
        if rc < 0 {
            return Ok(None);
        }
        Ok(clean_subchannel_code(&buf))
    }

    fn set_speed(&mut self, speed: Option<u32>) -> Result<()> {
        let kbps = speed.map(|x| x.saturating_mul(1764).saturating_add(5) / 10);
        self.set_speed_kbps(kbps)
    }
}

impl PlatformDrive {
    fn read_audio_raw(&mut self, lba: u32, count: u32, with_c2: bool) -> Result<CdAudio> {
        let fd = self.require_fd()?;
        let stride = if with_c2 { CD_SECTOR + C2_BYTES } else { CD_SECTOR };
        let area = if with_c2 {
            CD_SECTOR_AREA_USER | CD_SECTOR_AREA_ERROR_FLAGS
        } else {
            CD_SECTOR_AREA_USER
        };
        let max_sectors = (READ_CHUNK_BYTES / stride).max(1) as u32;

        let mut pcm = Vec::with_capacity((count as usize) * CD_SECTOR);
        let mut c2_out = if with_c2 {
            Some(Vec::with_capacity((count as usize) * C2_BYTES))
        } else {
            None
        };
        let mut scratch = vec![0u8; (max_sectors as usize) * stride];

        let mut remaining = count;
        let mut cur_lba = lba;
        while remaining > 0 {
            let chunk = remaining.min(max_sectors);
            let want = (chunk as usize) * stride;
            let mut req = DkCdRead {
                offset: u64::from(cur_lba) * (CD_SECTOR as u64),
                sector_area: area,
                sector_type: CD_SECTOR_TYPE_CDDA,
                reserved0080: [0; 6],
                buffer_length: want as u32,
                buffer: scratch.as_mut_ptr().cast::<c_void>(),
            };
            let rc = unsafe { libc::ioctl(fd, DKIOCCDREAD, &mut req) };
            if rc < 0 {
                return Err(Error::BadSector {
                    lba: u64::from(cur_lba),
                    reason: io::Error::last_os_error().to_string(),
                });
            }
            let got = (req.buffer_length as usize).min(want);
            if got < want {
                return Err(Error::BadSector {
                    lba: u64::from(cur_lba),
                    reason: format!("short DKIOCCDREAD transfer ({got} of {want} bytes)"),
                });
            }
            if let Some(ref mut c2_vec) = c2_out {
                let (chunk_pcm, chunk_c2) = deinterleave_cdda_c2(&scratch[..want], chunk as usize)?;
                pcm.extend_from_slice(&chunk_pcm);
                c2_vec.extend_from_slice(&chunk_c2);
            } else {
                pcm.extend_from_slice(&scratch[..want]);
            }
            remaining -= chunk;
            cur_lba += chunk;
        }
        Ok(CdAudio { pcm, c2: c2_out })
    }
}

/// Enumerate optical drives via IOKit (`IOCDBlockStorageDevice`, which also covers DVD/BD drives).
pub fn list_drives() -> Result<Vec<DriveInfo>> {
    let mut iter: IoIterator = 0;
    let matching = unsafe { IOServiceMatching(c"IOCDBlockStorageDevice".as_ptr()) };
    if matching.is_null() {
        return Ok(Vec::new());
    }
    let kr = unsafe { IOServiceGetMatchingServices(0, matching.cast_const().cast(), &mut iter) };
    if kr != KERN_SUCCESS {
        return Ok(Vec::new());
    }
    let _iter_guard = IoGuard(iter);
    let mounts = list_macos_mounts();
    let mut drives = Vec::new();
    let mut idx = 0usize;

    loop {
        let service = unsafe { IOIteratorNext(iter) };
        if service == 0 {
            break;
        }
        let _svc_guard = IoGuard(service);
        let reads_cd = unsafe { IOObjectConformsTo(service, c"IOCDBlockStorageDevice".as_ptr()) } != 0;
        let reads_dvd =
            unsafe { IOObjectConformsTo(service, c"IODVDBlockStorageDevice".as_ptr()) } != 0;
        let reads_bd = unsafe { IOObjectConformsTo(service, c"IOBDBlockStorageDevice".as_ptr()) } != 0;

        let (vendor, model, firmware) = read_drive_identity(service);
        let bsd_name = find_child_media_bsd_name(service);
        let (path, mount_point) = match bsd_name {
            Some(bsd) => {
                let dev = format!("/dev/{bsd}");
                let mnt = match_macos_mount(&dev, &mounts);
                (dev, mnt)
            }
            None => (format!("iokit:optical:{idx}"), None),
        };
        idx += 1;

        drives.push(DriveInfo {
            path,
            vendor,
            model,
            firmware,
            reads_cd,
            reads_dvd,
            reads_bd,
            mount_point,
        });
    }

    Ok(drives)
}

fn read_drive_identity(service: IoRegistryEntry) -> (String, String, String) {
    let mut vendor = String::new();
    let mut model = String::new();
    let mut firmware = String::new();

    if let Some(dict) = get_property_dict(service, c"Device Characteristics") {
        vendor = dict_get_string(dict.0, c"Vendor Name").unwrap_or_default();
        model = dict_get_string(dict.0, c"Product Name").unwrap_or_default();
        firmware = dict_get_string(dict.0, c"Product Revision Level").unwrap_or_default();
    }

    if vendor.is_empty() && model.is_empty() {
        let mut parents: IoIterator = 0;
        let kr = unsafe {
            IORegistryEntryCreateIterator(
                service,
                K_IO_SERVICE_PLANE,
                K_IO_REGISTRY_ITERATE_RECURSIVELY | K_IO_REGISTRY_ITERATE_PARENTS,
                &mut parents,
            )
        };
        if kr == KERN_SUCCESS {
            let _guard = IoGuard(parents);
            loop {
                let parent = unsafe { IOIteratorNext(parents) };
                if parent == 0 {
                    break;
                }
                let _p_guard = IoGuard(parent);
                if vendor.is_empty() {
                    vendor = get_property_string(parent, c"Vendor Identification").unwrap_or_default();
                }
                if model.is_empty() {
                    model = get_property_string(parent, c"Product Identification").unwrap_or_default();
                }
                if firmware.is_empty() {
                    firmware = get_property_string(parent, c"Product Revision Level").unwrap_or_default();
                }
                if !vendor.is_empty() && !model.is_empty() {
                    break;
                }
            }
        }
    }

    (vendor.trim().to_owned(), model.trim().to_owned(), firmware.trim().to_owned())
}

fn find_child_media_bsd_name(service: IoRegistryEntry) -> Option<String> {
    let mut children: IoIterator = 0;
    let kr = unsafe {
        IORegistryEntryCreateIterator(
            service,
            K_IO_SERVICE_PLANE,
            K_IO_REGISTRY_ITERATE_RECURSIVELY,
            &mut children,
        )
    };
    if kr != KERN_SUCCESS {
        return None;
    }
    let _guard = IoGuard(children);
    loop {
        let child = unsafe { IOIteratorNext(children) };
        if child == 0 {
            break;
        }
        let _c_guard = IoGuard(child);
        let is_optical_media = unsafe {
            IOObjectConformsTo(child, c"IOBDMedia".as_ptr()) != 0
                || IOObjectConformsTo(child, c"IODVDMedia".as_ptr()) != 0
                || IOObjectConformsTo(child, c"IOCDMedia".as_ptr()) != 0
        };
        if is_optical_media && let Some(name) = get_property_string(child, c"BSD Name") {
            return Some(name);
        }
    }
    None
}

fn query_iokit_media_profile(bsd_name: &str) -> MediaProfile {
    for class in [c"IOBDMedia", c"IODVDMedia", c"IOCDMedia"] {
        let mut iter: IoIterator = 0;
        let matching = unsafe { IOServiceMatching(class.as_ptr()) };
        if matching.is_null() {
            continue;
        }
        if unsafe { IOServiceGetMatchingServices(0, matching.cast_const().cast(), &mut iter) }
            != KERN_SUCCESS
        {
            continue;
        }
        let _iter_guard = IoGuard(iter);
        loop {
            let obj = unsafe { IOIteratorNext(iter) };
            if obj == 0 {
                break;
            }
            let _obj_guard = IoGuard(obj);
            if get_property_string(obj, c"BSD Name").as_deref() == Some(bsd_name) {
                let media_type = get_property_string(obj, c"Type").unwrap_or_default();
                return map_macos_media_type(class, &media_type);
            }
        }
    }
    MediaProfile::None
}

fn map_macos_media_type(class: &CStr, media_type: &str) -> MediaProfile {
    match media_type {
        "CD-ROM" => MediaProfile::CdRom,
        "CD-R" => MediaProfile::CdR,
        "CD-RW" => MediaProfile::CdRw,
        "DVD-ROM" => MediaProfile::Dvd(DvdProfile::Rom),
        "DVD-R" => MediaProfile::Dvd(DvdProfile::R),
        "DVD-RAM" => MediaProfile::Dvd(DvdProfile::Ram),
        "DVD-RW" => MediaProfile::Dvd(DvdProfile::RwSequential),
        "DVD+R" => MediaProfile::Dvd(DvdProfile::PlusR),
        "DVD+RW" => MediaProfile::Dvd(DvdProfile::PlusRw),
        "DVD+R DL" => MediaProfile::Dvd(DvdProfile::PlusRDl),
        "DVD-R DL" => MediaProfile::Dvd(DvdProfile::RDlSequential),
        "BD-ROM" => MediaProfile::Bd(BdProfile::Rom),
        "BD-R" => MediaProfile::Bd(BdProfile::RSrm),
        "BD-RE" => MediaProfile::Bd(BdProfile::Re),
        _ => {
            if class == c"IOBDMedia" {
                MediaProfile::Bd(BdProfile::Rom)
            } else if class == c"IODVDMedia" {
                MediaProfile::Dvd(DvdProfile::Rom)
            } else if class == c"IOCDMedia" {
                MediaProfile::CdRom
            } else {
                MediaProfile::None
            }
        }
    }
}

fn get_property_string(entry: IoRegistryEntry, key: &CStr) -> Option<String> {
    let cf_key = CfGuard(unsafe {
        CFStringCreateWithCString(null(), key.as_ptr(), K_CF_STRING_ENCODING_UTF8)
    });
    if cf_key.0.is_null() {
        return None;
    }
    let prop = CfGuard(unsafe { IORegistryEntryCreateCFProperty(entry, cf_key.0, null(), 0) });
    if prop.0.is_null() {
        return None;
    }
    cf_to_string(prop.0)
}

fn get_property_dict(entry: IoRegistryEntry, key: &CStr) -> Option<CfGuard> {
    let cf_key = CfGuard(unsafe {
        CFStringCreateWithCString(null(), key.as_ptr(), K_CF_STRING_ENCODING_UTF8)
    });
    if cf_key.0.is_null() {
        return None;
    }
    let prop = CfGuard(unsafe { IORegistryEntryCreateCFProperty(entry, cf_key.0, null(), 0) });
    if prop.0.is_null() {
        return None;
    }
    if unsafe { CFGetTypeID(prop.0) != CFDictionaryGetTypeID() } {
        return None;
    }
    Some(prop)
}

fn dict_get_string(dict: CFDictionaryRef, key: &CStr) -> Option<String> {
    let cf_key = CfGuard(unsafe {
        CFStringCreateWithCString(null(), key.as_ptr(), K_CF_STRING_ENCODING_UTF8)
    });
    if cf_key.0.is_null() {
        return None;
    }
    let val = unsafe { CFDictionaryGetValue(dict, cf_key.0) };
    if val.is_null() {
        return None;
    }
    cf_to_string(val)
}

fn cf_to_string(val: CFTypeRef) -> Option<String> {
    if unsafe { CFGetTypeID(val) != CFStringGetTypeID() } {
        return None;
    }
    let mut buf = [0 as c_char; 256];
    let ok = unsafe {
        CFStringGetCString(val, buf.as_mut_ptr(), buf.len() as CFIndex, K_CF_STRING_ENCODING_UTF8)
    };
    if ok == 0 {
        return None;
    }
    let s = unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().into_owned();
    Some(s)
}

fn list_macos_mounts() -> Vec<(String, PathBuf)> {
    let count = unsafe { libc::getfsstat(null_mut(), 0, libc::MNT_NOWAIT) };
    if count <= 0 {
        return Vec::new();
    }
    let mut stats: Vec<libc::statfs> = vec![unsafe { std::mem::zeroed() }; count as usize];
    let buf_bytes = (stats.len() * size_of::<libc::statfs>()) as c_int;
    let actual = unsafe { libc::getfsstat(stats.as_mut_ptr(), buf_bytes, libc::MNT_NOWAIT) };
    if actual <= 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(actual as usize);
    for st in &stats[..actual as usize] {
        let from = unsafe { CStr::from_ptr(st.f_mntfromname.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        let on = unsafe { CStr::from_ptr(st.f_mntonname.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        out.push((from, PathBuf::from(on)));
    }
    out
}

fn find_mount_for_bsd(bsd_path: &str) -> Option<PathBuf> {
    let mounts = list_macos_mounts();
    match_macos_mount(bsd_path, &mounts)
}

fn match_macos_mount(bsd_path: &str, mounts: &[(String, PathBuf)]) -> Option<PathBuf> {
    let prefix = format!("{bsd_path}s");
    mounts
        .iter()
        .find(|(from, _)| from == bsd_path || from.starts_with(&prefix))
        .map(|(_, mnt)| mnt.clone())
}

fn normalize_bsd_path(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("/dev/rdisk") {
        format!("/dev/disk{rest}")
    } else {
        path.to_owned()
    }
}

fn to_raw_disk_path(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("/dev/disk") {
        format!("/dev/rdisk{rest}")
    } else {
        path.to_owned()
    }
}

fn permission_denied_error(path: &str) -> Error {
    Error::other(format!(
        "permission denied accessing {path}: grant this application Removable Volumes / \
         Full Disk Access in macOS System Settings -> Privacy & Security"
    ))
}
