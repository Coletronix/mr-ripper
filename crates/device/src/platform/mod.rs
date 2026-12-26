//! OS-specific optical drive discovery and transport backends.

#[cfg(target_os = "linux")]
pub mod linux;

#[cfg(target_os = "windows")]
pub mod windows;

#[cfg(target_os = "macos")]
pub mod macos;

#[cfg(target_os = "linux")]
pub use linux::{PlatformDrive, list_drives};

#[cfg(target_os = "windows")]
pub use windows::{PlatformDrive, list_drives};

#[cfg(target_os = "macos")]
pub use macos::{PlatformDrive, list_drives};

#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
mod unsupported {
    use crate::types::{DriveInfo, MediaProfile, MediaState};
    use mrr_core::{CdAudio, CdDrive, Error, Result, SectorReader, Toc};

    pub fn list_drives() -> Result<Vec<DriveInfo>> {
        Ok(Vec::new())
    }

    pub struct PlatformDrive {
        info: DriveInfo,
    }

    impl PlatformDrive {
        pub fn open(_path: &str) -> Result<Self> {
            Err(Error::other("optical drives are not supported on this platform"))
        }
        pub fn info(&self) -> &DriveInfo {
            &self.info
        }
        pub fn media_state(&mut self) -> Result<MediaState> {
            Err(Error::other("unsupported platform"))
        }
        pub fn profile(&mut self) -> Result<MediaProfile> {
            Err(Error::other("unsupported platform"))
        }
        pub fn eject(&mut self) -> Result<()> {
            Err(Error::other("unsupported platform"))
        }
        pub fn close_tray(&mut self) -> Result<()> {
            Err(Error::other("unsupported platform"))
        }
        pub fn lock_tray(&mut self, _locked: bool) -> Result<()> {
            Err(Error::other("unsupported platform"))
        }
        pub fn set_speed_kbps(&mut self, _kbps: Option<u32>) -> Result<()> {
            Err(Error::other("unsupported platform"))
        }
        pub fn blu_ray_has_aacs(&mut self) -> Result<Option<bool>> {
            Err(Error::other("unsupported platform"))
        }
        pub fn dvd_has_css(&mut self) -> Result<Option<bool>> {
            Err(Error::other("unsupported platform"))
        }
    }

    impl SectorReader for PlatformDrive {
        fn sector_count(&self) -> u64 {
            0
        }
        fn read_sectors(&mut self, _lba: u64, _buf: &mut [u8]) -> Result<()> {
            Err(Error::other("unsupported platform"))
        }
    }

    impl CdDrive for PlatformDrive {
        fn model(&self) -> (String, String) {
            (String::new(), String::new())
        }
        fn toc(&mut self) -> Result<Toc> {
            Err(Error::other("unsupported platform"))
        }
        fn supports_c2(&mut self) -> bool {
            false
        }
        fn read_audio(&mut self, _lba: i32, _count: u32, _c2: bool) -> Result<CdAudio> {
            Err(Error::other("unsupported platform"))
        }
        fn cd_text(&mut self) -> Result<Option<Vec<u8>>> {
            Err(Error::other("unsupported platform"))
        }
        fn isrc(&mut self, _track: u8) -> Result<Option<String>> {
            Err(Error::other("unsupported platform"))
        }
        fn catalog_number(&mut self) -> Result<Option<String>> {
            Err(Error::other("unsupported platform"))
        }
        fn set_speed(&mut self, _speed: Option<u32>) -> Result<()> {
            Err(Error::other("unsupported platform"))
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
pub use unsupported::{PlatformDrive, list_drives};
