//! Optical drives: enumeration, SCSI/MMC commands, sector and CD audio reads on Linux, Windows and macOS.

pub mod buf;
pub mod platform;
pub mod scsi;
pub mod types;

pub use types::{BdProfile, DriveInfo, DvdProfile, MediaProfile, MediaState};

use mrr_core::{CdAudio, CdDrive, Result, SectorReader, Toc};

/// List optical drives currently attached to this machine.
pub fn list_drives() -> Result<Vec<DriveInfo>> {
    platform::list_drives()
}

/// An open optical drive supporting data sector reads (`SectorReader`), CD audio extraction
/// (`CdDrive`), media state/profile inspection, copyright detection, speed control, and tray control.
pub struct Drive {
    inner: platform::PlatformDrive,
}

impl Drive {
    /// Open an optical drive by its platform device path (`/dev/sr0`, `\\.\D:`, `/dev/disk4`).
    ///
    /// Succeeds even when the tray is empty or open.
    pub fn open(path: &str) -> Result<Self> {
        Ok(Self { inner: platform::PlatformDrive::open(path)? })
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

    /// Set the drive's read speed in kB/s, or `None` to restore maximum speed.
    pub fn set_speed_kbps(&mut self, kbps: Option<u32>) -> Result<()> {
        self.inner.set_speed_kbps(kbps)
    }

    /// Returns `Ok(Some(true))` if a Blu-ray disc with AACS is present, `Ok(Some(false))` for an
    /// unencrypted Blu-ray, or `Ok(None)` when the current medium is not a Blu-ray.
    pub fn blu_ray_has_aacs(&mut self) -> Result<Option<bool>> {
        self.inner.blu_ray_has_aacs()
    }

    /// Returns `Ok(Some(true))` if a CSS-encrypted DVD is present, `Ok(Some(false))` for an
    /// unencrypted DVD, or `Ok(None)` when the current medium is not a DVD.
    pub fn dvd_has_css(&mut self) -> Result<Option<bool>> {
        self.inner.dvd_has_css()
    }
}

impl SectorReader for Drive {
    fn sector_count(&self) -> u64 {
        self.inner.sector_count()
    }

    fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
        self.inner.read_sectors(lba, buf)
    }
}

impl CdDrive for Drive {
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
