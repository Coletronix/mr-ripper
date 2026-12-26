//! Windows optical drive backend: `GetLogicalDrives`/`DRIVE_CDROM` enumeration and
//! `IOCTL_SCSI_PASS_THROUGH_DIRECT` with DMA-aligned buffers.

use crate::buf::AlignedBuffer;
use crate::scsi::{DataDirection, ScsiDrive, ScsiResponse, ScsiTransport};
use crate::types::{DriveInfo, MediaProfile, MediaState};
use mrr_core::{CdAudio, CdDrive, Error, Result, SECTOR, SectorReader, Toc};
use std::ffi::c_void;
use std::io;
use std::mem::{offset_of, size_of};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::time::Duration;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW,
    GetLogicalDrives, GetVolumeInformationW, OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_ADAPTER_DESCRIPTOR,
    STORAGE_PROPERTY_QUERY, StorageAdapterProperty,
};
use windows_sys::Win32::System::WindowsProgramming::DRIVE_CDROM;

/// `CTL_CODE(IOCTL_SCSI_BASE (0x4), 0x0405, METHOD_BUFFERED (0), FILE_READ_ACCESS | FILE_WRITE_ACCESS (3))`
const IOCTL_SCSI_PASS_THROUGH_DIRECT: u32 = 0x0004_D014;
const SCSI_IOCTL_DATA_OUT: u8 = 0;
const SCSI_IOCTL_DATA_IN: u8 = 1;
const SCSI_IOCTL_DATA_UNSPECIFIED: u8 = 2;

const DEFAULT_MAX_TRANSFER: usize = 64 * 1024;
const MIN_MAX_TRANSFER: usize = 32 * 1024;
const MAX_MAX_TRANSFER: usize = 128 * 1024;
const DEFAULT_BUFFER_ALIGN: usize = 4096;

/// `<ntddscsi.h>` `SCSI_PASS_THROUGH_DIRECT` (56 bytes on 64-bit, 44 bytes on 32-bit).
#[repr(C)]
struct ScsiPassThroughDirect {
    length: u16,
    scsi_status: u8,
    path_id: u8,
    target_id: u8,
    lun: u8,
    cdb_length: u8,
    sense_info_length: u8,
    data_in: u8,
    data_transfer_length: u32,
    timeout_value: u32,
    data_buffer: *mut c_void,
    sense_info_offset: u32,
    cdb: [u8; 16],
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<ScsiPassThroughDirect>() == 56);
    assert!(offset_of!(ScsiPassThroughDirect, data_transfer_length) == 12);
    assert!(offset_of!(ScsiPassThroughDirect, data_buffer) == 24);
    assert!(offset_of!(ScsiPassThroughDirect, sense_info_offset) == 32);
    assert!(offset_of!(ScsiPassThroughDirect, cdb) == 36);
};

#[repr(C)]
struct SptdWithSense {
    sptd: ScsiPassThroughDirect,
    _filler: u32,
    sense: [u8; 64],
}

/// Windows `IOCTL_SCSI_PASS_THROUGH_DIRECT` transport.
pub struct WindowsSptd {
    handle: HANDLE,
    path: String,
    buffer_align: usize,
    max_transfer: usize,
    bounce: AlignedBuffer,
}

// SAFETY: A Win32 device HANDLE is safe to send between threads when access is `&mut self`.
unsafe impl Send for WindowsSptd {}

impl Drop for WindowsSptd {
    fn drop(&mut self) {
        if self.handle != INVALID_HANDLE_VALUE && self.handle != 0 {
            unsafe {
                CloseHandle(self.handle);
            }
        }
    }
}

impl WindowsSptd {
    pub fn open(path: &str) -> Result<Self> {
        let normalized = normalize_windows_device_path(path);
        let wide = to_wide_null(&normalized);

        // Windows generally allows non-admin users to open optical drives with GENERIC_READ | GENERIC_WRITE,
        // which IOCTL_SCSI_PASS_THROUGH_DIRECT requires.
        let mut handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                0,
            )
        };

        if handle == INVALID_HANDLE_VALUE {
            let err_code = unsafe { GetLastError() };
            if err_code == ERROR_ACCESS_DENIED {
                handle = unsafe {
                    CreateFileW(
                        wide.as_ptr(),
                        GENERIC_READ,
                        FILE_SHARE_READ | FILE_SHARE_WRITE,
                        null(),
                        OPEN_EXISTING,
                        FILE_ATTRIBUTE_NORMAL,
                        0,
                    )
                };
                if handle == INVALID_HANDLE_VALUE {
                    return Err(permission_denied_error(&normalized));
                }
            } else {
                return Err(Error::Io(io::Error::from_raw_os_error(err_code as i32)));
            }
        }

        let (buffer_align, max_transfer) = query_adapter_limits(handle);
        let bounce = AlignedBuffer::new(max_transfer, buffer_align);
        Ok(Self { handle, path: normalized, buffer_align, max_transfer, bounce })
    }
}

impl ScsiTransport for WindowsSptd {
    fn execute(
        &mut self,
        cdb: &[u8],
        dir: DataDirection,
        data: &mut [u8],
        timeout: Duration,
    ) -> Result<ScsiResponse> {
        if cdb.is_empty() || cdb.len() > 16 {
            return Err(Error::other(format!("invalid SCSI CDB length {}", cdb.len())));
        }

        // Ensure the DMA buffer always meets the adapter's AlignmentMask (at least page-aligned).
        if data.len() > self.bounce.len() {
            self.bounce = AlignedBuffer::new(data.len(), self.buffer_align);
        }
        if dir == DataDirection::ToDevice && !data.is_empty() {
            self.bounce.as_mut_slice()[..data.len()].copy_from_slice(data);
        } else if dir == DataDirection::FromDevice && !data.is_empty() {
            self.bounce.as_mut_slice()[..data.len()].fill(0);
        }

        let data_in = match dir {
            DataDirection::None => SCSI_IOCTL_DATA_UNSPECIFIED,
            DataDirection::FromDevice => SCSI_IOCTL_DATA_IN,
            DataDirection::ToDevice => SCSI_IOCTL_DATA_OUT,
        };
        let timeout_secs = timeout.as_secs().clamp(1, u64::from(u32::MAX)) as u32;

        let mut req = SptdWithSense {
            sptd: ScsiPassThroughDirect {
                length: size_of::<ScsiPassThroughDirect>() as u16,
                scsi_status: 0,
                path_id: 0,
                target_id: 0,
                lun: 0,
                cdb_length: cdb.len() as u8,
                sense_info_length: 64,
                data_in,
                data_transfer_length: data.len() as u32,
                timeout_value: timeout_secs,
                data_buffer: if data.is_empty() {
                    null_mut()
                } else {
                    self.bounce.as_mut_ptr().cast::<c_void>()
                },
                sense_info_offset: offset_of!(SptdWithSense, sense) as u32,
                cdb: [0u8; 16],
            },
            _filler: 0,
            sense: [0u8; 64],
        };
        req.sptd.cdb[..cdb.len()].copy_from_slice(cdb);

        let mut bytes_returned = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                self.handle,
                IOCTL_SCSI_PASS_THROUGH_DIRECT,
                (&raw const req).cast::<c_void>(),
                size_of::<SptdWithSense>() as u32,
                (&raw mut req).cast::<c_void>(),
                size_of::<SptdWithSense>() as u32,
                &raw mut bytes_returned,
                null_mut(),
            )
        };

        if ok == 0 {
            let code = unsafe { GetLastError() };
            if code == ERROR_ACCESS_DENIED {
                return Err(permission_denied_error(&self.path));
            }
            return Err(Error::Io(io::Error::from_raw_os_error(code as i32)));
        }

        let transferred = (req.sptd.data_transfer_length as usize).min(data.len());
        if dir == DataDirection::FromDevice && transferred > 0 {
            data[..transferred].copy_from_slice(&self.bounce.as_slice()[..transferred]);
        }

        let sense_len = usize::from(req.sptd.sense_info_length).min(req.sense.len());
        Ok(ScsiResponse {
            status: req.sptd.scsi_status,
            sense: req.sense[..sense_len].to_vec(),
            transferred,
        })
    }

    fn max_transfer_bytes(&self) -> usize {
        self.max_transfer
    }
}

/// Platform drive wrapper on Windows.
pub struct PlatformDrive {
    inner: ScsiDrive<WindowsSptd>,
}

impl PlatformDrive {
    pub fn open(path: &str) -> Result<Self> {
        let normalized = normalize_windows_device_path(path);
        let transport = WindowsSptd::open(&normalized)?;
        let mount_point = volume_mount_for_device(&normalized);
        let inner = ScsiDrive::init(transport, normalized, mount_point)?;
        Ok(Self { inner })
    }

    pub fn info(&self) -> &DriveInfo {
        self.inner.info()
    }
    pub fn media_state(&mut self) -> Result<MediaState> {
        self.inner.media_state()
    }
    pub fn profile(&mut self) -> Result<MediaProfile> {
        self.inner.profile()
    }
    pub fn eject(&mut self) -> Result<()> {
        self.inner.eject()
    }
    pub fn close_tray(&mut self) -> Result<()> {
        self.inner.close_tray()
    }
    pub fn lock_tray(&mut self, locked: bool) -> Result<()> {
        self.inner.lock_tray(locked)
    }
    pub fn set_speed_kbps(&mut self, kbps: Option<u32>) -> Result<()> {
        self.inner.set_speed_kbps(kbps)
    }
    pub fn blu_ray_has_aacs(&mut self) -> Result<Option<bool>> {
        self.inner.blu_ray_has_aacs()
    }
    pub fn dvd_has_css(&mut self) -> Result<Option<bool>> {
        self.inner.dvd_has_css()
    }
}

impl SectorReader for PlatformDrive {
    fn sector_count(&self) -> u64 {
        self.inner.sector_count()
    }
    fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
        self.inner.read_sectors(lba, buf)
    }
}

impl CdDrive for PlatformDrive {
    fn model(&self) -> (String, String) {
        self.inner.model()
    }
    fn toc(&mut self) -> Result<Toc> {
        self.inner.toc()
    }
    fn supports_c2(&mut self) -> bool {
        self.inner.supports_c2()
    }
    fn read_audio(&mut self, lba: i32, count: u32, c2: bool) -> Result<CdAudio> {
        self.inner.read_audio(lba, count, c2)
    }
    fn cd_text(&mut self) -> Result<Option<Vec<u8>>> {
        self.inner.cd_text()
    }
    fn isrc(&mut self, track: u8) -> Result<Option<String>> {
        self.inner.isrc(track)
    }
    fn catalog_number(&mut self) -> Result<Option<String>> {
        self.inner.catalog_number()
    }
    fn set_speed(&mut self, speed: Option<u32>) -> Result<()> {
        self.inner.set_speed(speed)
    }
}

/// Enumerate Windows optical drives (`DRIVE_CDROM`) across drive letters `A:`..`Z:`.
pub fn list_drives() -> Result<Vec<DriveInfo>> {
    let mask = unsafe { GetLogicalDrives() };
    let mut drives = Vec::new();
    for bit in 0..26u32 {
        if (mask & (1u32 << bit)) == 0 {
            continue;
        }
        let letter = (b'A' + bit as u8) as char;
        let root = format!("{letter}:\\");
        let root_wide = to_wide_null(&root);
        let kind = unsafe { GetDriveTypeW(root_wide.as_ptr()) };
        if kind != DRIVE_CDROM {
            continue;
        }

        let dev_path = format!(r"\\.\{letter}:");
        let mount_point = if volume_is_mounted(&root_wide) { Some(PathBuf::from(root)) } else { None };

        if let Ok(transport) = WindowsSptd::open(&dev_path)
            && let Ok(drive) = ScsiDrive::init(transport, dev_path.clone(), mount_point.clone())
        {
            drives.push(drive.info().clone());
        } else {
            drives.push(DriveInfo { path: dev_path, mount_point, ..Default::default() });
        }
    }
    Ok(drives)
}

fn query_adapter_limits(handle: HANDLE) -> (usize, usize) {
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageAdapterProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut desc: STORAGE_ADAPTER_DESCRIPTOR = unsafe { std::mem::zeroed() };
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            (&raw const query).cast::<c_void>(),
            size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            (&raw mut desc).cast::<c_void>(),
            size_of::<STORAGE_ADAPTER_DESCRIPTOR>() as u32,
            &raw mut returned,
            null_mut(),
        )
    };
    if ok == 0 {
        return (DEFAULT_BUFFER_ALIGN, DEFAULT_MAX_TRANSFER);
    }

    let align_from_mask = (desc.AlignmentMask as usize).saturating_add(1).next_power_of_two();
    let buffer_align = align_from_mask.max(DEFAULT_BUFFER_ALIGN);

    let max_len = usize::try_from(desc.MaximumTransferLength).unwrap_or(DEFAULT_MAX_TRANSFER);
    let max_pages_bytes = usize::try_from(desc.MaximumPhysicalPages)
        .unwrap_or(usize::MAX / 4096)
        .saturating_mul(4096);
    let raw_limit = match (max_len > 0, max_pages_bytes > 0) {
        (true, true) => max_len.min(max_pages_bytes),
        (true, false) => max_len,
        (false, true) => max_pages_bytes,
        (false, false) => DEFAULT_MAX_TRANSFER,
    };
    let clamped = raw_limit.clamp(MIN_MAX_TRANSFER, MAX_MAX_TRANSFER);
    let max_transfer = (clamped / SECTOR).max(1) * SECTOR;

    (buffer_align, max_transfer)
}

fn volume_mount_for_device(dev_path: &str) -> Option<PathBuf> {
    let rest = dev_path.strip_prefix(r"\\.\")?;
    let mut chars = rest.chars();
    let letter = chars.next()?;
    if chars.next() == Some(':') && chars.next().is_none() && letter.is_ascii_alphabetic() {
        let root = format!("{}:\\", letter.to_ascii_uppercase());
        if volume_is_mounted(&to_wide_null(&root)) {
            return Some(PathBuf::from(root));
        }
    }
    None
}

fn volume_is_mounted(root_wide: &[u16]) -> bool {
    let mut vol_name = [0u16; 261];
    let ok = unsafe {
        GetVolumeInformationW(
            root_wide.as_ptr(),
            vol_name.as_mut_ptr(),
            vol_name.len() as u32,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            0,
        )
    };
    ok != 0
}

fn normalize_windows_device_path(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.starts_with(r"\\.\") {
        return trimmed.to_owned();
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return format!(r"\\.\{}:", (bytes[0] as char).to_ascii_uppercase());
    }
    trimmed.to_owned()
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn permission_denied_error(path: &str) -> Error {
    Error::other(format!(
        "access denied opening {path}: optical drives on Windows normally allow non-admin \
         read/write access; close any program holding an exclusive lock on the drive, check \
         security software, or try running as Administrator if Group Policy restricts CD-ROM access"
    ))
}
