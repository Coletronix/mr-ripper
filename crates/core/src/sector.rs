use crate::Result;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Bytes in a data sector of DVD, Blu-ray and CD-ROM mode 1.
pub const SECTOR: usize = 2048;

/// Random access to a disc's (or an ISO image's) 2048-byte logical sectors.
pub trait SectorReader: Send {
    fn sector_count(&self) -> u64;
    /// Fill `buf` (a whole number of sectors) from `lba`. A read past the end is an error.
    fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<()>;
}

impl<T: SectorReader + ?Sized> SectorReader for Box<T> {
    fn sector_count(&self) -> u64 {
        (**self).sector_count()
    }
    fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
        (**self).read_sectors(lba, buf)
    }
}

/// An ISO image.
pub struct FileSectorReader {
    file: File,
    sectors: u64,
}

impl FileSectorReader {
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path)?;
        let sectors = file.metadata()?.len() / SECTOR as u64;
        Ok(Self { file, sectors })
    }
}

impl SectorReader for FileSectorReader {
    fn sector_count(&self) -> u64 {
        self.sectors
    }
    fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
        self.file.seek(SeekFrom::Start(lba * SECTOR as u64))?;
        self.file.read_exact(buf)?;
        Ok(())
    }
}
