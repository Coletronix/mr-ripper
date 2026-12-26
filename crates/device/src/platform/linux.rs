//! Linux optical drive backend: `/sys/class/block` enumeration and `SG_IO` pass-through.

use crate::scsi::{DataDirection, ScsiDrive, ScsiResponse, ScsiTransport};
use crate::types::{DriveInfo, MediaProfile, MediaState};
use log::debug;
use mrr_core::{CdAudio, CdDrive, Error, Result, SECTOR, SectorReader, Toc};
use std::ffi::{CString, c_int, c_uint, c_ulong, c_void};
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::time::Duration;

const SG_IO: c_ulong = 0x2285;
const SG_DXFER_NONE: c_int = -1;
const SG_DXFER_TO_DEV: c_int = -2;
const SG_DXFER_FROM_DEV: c_int = -3;
const DRIVER_SENSE: u16 = 0x08;

const CDROMEJECT: c_ulong = 0x5309;
const CDROMCLOSETRAY: c_ulong = 0x5319;

const DEFAULT_MAX_TRANSFER: usize = 64 * 1024;
const MIN_MAX_TRANSFER: usize = 32 * 1024;
const MAX_MAX_TRANSFER: usize = 128 * 1024;

#[repr(C)]
struct SgIoHdr {
    interface_id: c_int,
    dxfer_direction: c_int,
    cmd_len: u8,
    mx_sb_len: u8,
    iovec_count: u16,
    dxfer_len: c_uint,
    dxferp: *mut c_void,
    cmdp: *const u8,
    sbp: *mut u8,
    timeout: c_uint,
    flags: c_uint,
    pack_id: c_int,
    usr_ptr: *mut c_void,
    status: u8,
    masked_status: u8,
    msg_status: u8,
    sb_len_wr: u8,
    host_status: u16,
    driver_status: u16,
    resid: c_int,
    duration: c_uint,
    info: c_uint,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<SgIoHdr>() == 88);
    assert!(std::mem::offset_of!(SgIoHdr, dxferp) == 16);
    assert!(std::mem::offset_of!(SgIoHdr, status) == 64);
    assert!(std::mem::offset_of!(SgIoHdr, resid) == 72);
};

/// Linux `SG_IO` SCSI transport over `/dev/srN`.
pub struct LinuxSgIo {
    fd: OwnedFd,
    path: String,
    max_transfer: usize,
}

impl LinuxSgIo {
    pub fn open(path: &str) -> Result<Self> {
        let c_path = CString::new(path)
            .map_err(|_| Error::other(format!("device path contains NUL byte: {path}")))?;

        // Open O_RDWR | O_NONBLOCK first so tray/speed SCSI commands pass Linux's blk_verify_command,
        // and empty trays do not block or fail with ENOMEDIUM.
        let mut raw_fd = unsafe {
            libc::open(c_path.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC)
        };
        if raw_fd < 0 {
            let err = io::Error::last_os_error();
            if matches!(err.raw_os_error(), Some(libc::EACCES | libc::EROFS | libc::EPERM)) {
                raw_fd = unsafe {
                    libc::open(
                        c_path.as_ptr(),
                        libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC,
                    )
                };
                if raw_fd < 0 {
                    let ro_err = io::Error::last_os_error();
                    return Err(map_open_error(path, ro_err));
                }
                debug!("opened {path} read-only; tray/speed commands may require cdrom group write access");
            } else {
                return Err(map_open_error(path, err));
            }
        }

        // SAFETY: `raw_fd >= 0` was just returned by `libc::open`.
        let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        let max_transfer = query_max_transfer(path);
        Ok(Self { fd, path: path.to_owned(), max_transfer })
    }

    fn ioctl_simple(&self, request: c_ulong) -> Result<()> {
        let rc = unsafe { libc::ioctl(self.fd.as_raw_fd(), request, 0) };
        if rc < 0 {
            Err(map_open_error(&self.path, io::Error::last_os_error()))
        } else {
            Ok(())
        }
    }
}

impl ScsiTransport for LinuxSgIo {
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
        let dxfer_direction = match dir {
            DataDirection::None => SG_DXFER_NONE,
            DataDirection::FromDevice => SG_DXFER_FROM_DEV,
            DataDirection::ToDevice => SG_DXFER_TO_DEV,
        };
        let mut sense = [0u8; 64];
        let timeout_ms = timeout.as_millis().clamp(1000, u128::from(u32::MAX)) as c_uint;

        let mut hdr = SgIoHdr {
            interface_id: i32::from(b'S'),
            dxfer_direction,
            cmd_len: cdb.len() as u8,
            mx_sb_len: sense.len() as u8,
            iovec_count: 0,
            dxfer_len: data.len() as c_uint,
            dxferp: if data.is_empty() {
                std::ptr::null_mut()
            } else {
                data.as_mut_ptr().cast::<c_void>()
            },
            cmdp: cdb.as_ptr(),
            sbp: sense.as_mut_ptr(),
            timeout: timeout_ms,
            flags: 0,
            pack_id: 0,
            usr_ptr: std::ptr::null_mut(),
            status: 0,
            masked_status: 0,
            msg_status: 0,
            sb_len_wr: 0,
            host_status: 0,
            driver_status: 0,
            resid: 0,
            duration: 0,
            info: 0,
        };

        loop {
            let rc = unsafe { libc::ioctl(self.fd.as_raw_fd(), SG_IO, &mut hdr) };
            if rc == 0 {
                break;
            }
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(map_open_error(&self.path, err));
        }

        let sb_len = usize::from(hdr.sb_len_wr).min(sense.len());
        let bad_driver = hdr.driver_status & !DRIVER_SENSE;
        if hdr.host_status != 0 && hdr.status == 0 && sb_len == 0 {
            return Err(Error::other(format!(
                "SG_IO host error on {} for opcode 0x{:02X}: host_status=0x{:04X}, driver_status=0x{:04X}",
                self.path, cdb[0], hdr.host_status, hdr.driver_status
            )));
        }
        if bad_driver != 0 && hdr.status == 0 && sb_len == 0 {
            return Err(Error::other(format!(
                "SG_IO driver error on {} for opcode 0x{:02X}: driver_status=0x{:04X}",
                self.path, cdb[0], hdr.driver_status
            )));
        }

        let resid = usize::try_from(hdr.resid).unwrap_or(0);
        let transferred = data.len().saturating_sub(resid);
        Ok(ScsiResponse { status: hdr.status, sense: sense[..sb_len].to_vec(), transferred })
    }

    fn max_transfer_bytes(&self) -> usize {
        self.max_transfer
    }
}

/// Platform drive wrapper on Linux.
pub struct PlatformDrive {
    inner: ScsiDrive<LinuxSgIo>,
}

impl PlatformDrive {
    pub fn open(path: &str) -> Result<Self> {
        let transport = LinuxSgIo::open(path)?;
        let mount_point = find_mount_point(path);
        let inner = ScsiDrive::init(transport, path.to_owned(), mount_point)?;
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
        match self.inner.eject() {
            Ok(()) => Ok(()),
            Err(err) => {
                debug!("SCSI eject failed ({err}), trying CDROMEJECT ioctl");
                self.inner.transport().ioctl_simple(CDROMEJECT).map_err(|_| err)
            }
        }
    }

    pub fn close_tray(&mut self) -> Result<()> {
        match self.inner.close_tray() {
            Ok(()) => Ok(()),
            Err(err) => {
                debug!("SCSI close_tray failed ({err}), trying CDROMCLOSETRAY ioctl");
                self.inner.transport().ioctl_simple(CDROMCLOSETRAY).map_err(|_| err)
            }
        }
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

/// Enumerate `/dev/srN` optical drives via `/sys/class/block`.
pub fn list_drives() -> Result<Vec<DriveInfo>> {
    let entries = match fs::read_dir("/sys/class/block") {
        Ok(rd) => rd,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };

    let mut names: Vec<(u32, String)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(rest) = name.strip_prefix("sr")
            && let Ok(num) = rest.parse::<u32>()
        {
            names.push((num, name));
        }
    }
    names.sort_by_key(|(num, _)| *num);

    let mounts = parse_proc_mounts();
    let cdrom_info = fs::read_to_string("/proc/sys/dev/cdrom/info").ok();

    let mut drives = Vec::with_capacity(names.len());
    for (_, name) in names {
        let sys_dev = PathBuf::from("/sys/class/block").join(&name).join("device");
        // Verify SCSI peripheral type 5 (CD/DVD/BD ROM) when sysfs exposes it.
        if let Ok(t) = fs::read_to_string(sys_dev.join("type"))
            && t.trim() != "5"
        {
            continue;
        }

        let dev_path = format!("/dev/{name}");
        let mount_point = match_mount_point(&dev_path, &mounts);

        // Prefer live SCSI INQUIRY + GET CONFIGURATION so `reads_bd` is accurate.
        if let Ok(transport) = LinuxSgIo::open(&dev_path)
            && let Ok(drive) = ScsiDrive::init(transport, dev_path.clone(), mount_point.clone())
        {
            let mut info = drive.info().clone();
            if info.vendor.is_empty() {
                info.vendor = read_sysfs_trimmed(&sys_dev.join("vendor"));
            }
            if info.model.is_empty() {
                info.model = read_sysfs_trimmed(&sys_dev.join("model"));
            }
            if info.firmware.is_empty() {
                info.firmware = read_sysfs_trimmed(&sys_dev.join("rev"));
            }
            drives.push(info);
            continue;
        }

        // Fallback when the user lacks permission to open `/dev/srN` yet: still report the drive.
        let (reads_cd, reads_dvd) = cdrom_info
            .as_deref()
            .and_then(|txt| parse_cdrom_info_caps(txt, &name))
            .unwrap_or((true, false));

        drives.push(DriveInfo {
            path: dev_path,
            vendor: read_sysfs_trimmed(&sys_dev.join("vendor")),
            model: read_sysfs_trimmed(&sys_dev.join("model")),
            firmware: read_sysfs_trimmed(&sys_dev.join("rev")),
            reads_cd,
            reads_dvd,
            reads_bd: false,
            mount_point,
        });
    }

    Ok(drives)
}

fn map_open_error(path: &str, err: io::Error) -> Error {
    if err.kind() == io::ErrorKind::PermissionDenied
        || matches!(err.raw_os_error(), Some(libc::EACCES | libc::EPERM))
    {
        Error::other(format!(
            "permission denied accessing {path}: add your user to the `cdrom` group \
             (e.g. `sudo usermod -aG cdrom $USER`, then log out and back in)"
        ))
    } else {
        Error::Io(err)
    }
}

fn read_sysfs_trimmed(path: &Path) -> String {
    fs::read_to_string(path).map(|s| s.trim().to_owned()).unwrap_or_default()
}

fn query_max_transfer(path: &str) -> usize {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path));
    let Some(name) = canonical.file_name().and_then(|n| n.to_str()) else {
        return DEFAULT_MAX_TRANSFER;
    };
    let sys_path = format!("/sys/block/{name}/queue/max_sectors_kb");
    let kb = fs::read_to_string(sys_path)
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok());
    match kb {
        Some(k) if k > 0 => {
            let bytes = k.saturating_mul(1024).clamp(MIN_MAX_TRANSFER, MAX_MAX_TRANSFER);
            (bytes / SECTOR).max(1) * SECTOR
        }
        _ => DEFAULT_MAX_TRANSFER,
    }
}

fn find_mount_point(dev_path: &str) -> Option<PathBuf> {
    let mounts = parse_proc_mounts();
    match_mount_point(dev_path, &mounts)
}

fn parse_proc_mounts() -> Vec<(String, PathBuf)> {
    let text = fs::read_to_string("/proc/self/mounts")
        .or_else(|_| fs::read_to_string("/proc/mounts"))
        .unwrap_or_default();
    parse_mounts_text(&text)
}

pub(crate) fn parse_mounts_text(text: &str) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(dev) = parts.next() else { continue };
        let Some(mnt) = parts.next() else { continue };
        if dev.starts_with('/') {
            out.push((unescape_mount_field(dev), PathBuf::from(unescape_mount_field(mnt))));
        }
    }
    out
}

fn match_mount_point(dev_path: &str, mounts: &[(String, PathBuf)]) -> Option<PathBuf> {
    let target = fs::canonicalize(dev_path).unwrap_or_else(|_| PathBuf::from(dev_path));
    for (dev, mnt) in mounts {
        if dev == dev_path {
            return Some(mnt.clone());
        }
        if let Ok(canon) = fs::canonicalize(dev)
            && canon == target
        {
            return Some(mnt.clone());
        }
    }
    None
}

pub(crate) fn unescape_mount_field(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && bytes[i + 1..i + 4].iter().all(|b| (b'0'..=b'7').contains(b))
        {
            let val =
                ((bytes[i + 1] - b'0') << 6) | ((bytes[i + 2] - b'0') << 3) | (bytes[i + 3] - b'0');
            out.push(val);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(crate) fn parse_cdrom_info_caps(text: &str, dev_name: &str) -> Option<(bool, bool)> {
    let mut col = None;
    let mut reads_dvd = false;
    for line in text.lines() {
        let Some((key, val)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let cols: Vec<&str> = val.split_whitespace().collect();
        if key == "drive name" {
            col = cols.iter().position(|&c| c == dev_name);
        } else if key == "Can read DVD"
            && let Some(idx) = col
            && cols.get(idx).copied() == Some("1")
        {
            reads_dvd = true;
        }
    }
    col.map(|_| (true, reads_dvd))
}
