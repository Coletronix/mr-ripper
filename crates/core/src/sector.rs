use crate::{Error, Result};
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

/// Tells a damaged place on a disc from a disc, drive or network share that is gone. To a copy both look like sectors that
/// cannot be read, and it would fill everything that is left with nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Presence {
    first: Option<u64>,
    last: Option<u64>,
}

impl Presence {
    /// This sector could be read.
    pub fn saw(&mut self, lba: u64) {
        self.first.get_or_insert(lba);
        self.last = Some(lba);
    }
    /// To be asked when a stretch could not be read at all: fails when nothing can be read any more, not even what could
    /// be read before.
    pub fn check(&self, mut read: impl FnMut(u64) -> Result<()>) -> Result<()> {
        let known = [self.last, self.first];
        // Several times each, as one of them may itself be hard to read.
        let mut tries = known.iter().flatten().cycle().take(known.iter().flatten().count() * 3).peekable();
        if tries.peek().is_none() || tries.any(|lba| read(*lba).is_ok()) { Ok(()) } else { Err(Error::NoDisc) }
    }
    pub fn check_reader(&self, reader: &mut dyn SectorReader) -> Result<()> {
        self.check(|lba| reader.read_sectors(lba, &mut [0; SECTOR]))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_is_only_gone_when_nothing_can_be_read() {
        let mut presence = Presence::default();
        assert!(presence.check(|_| Err(Error::other("bad"))).is_ok(), "nothing was ever read, so there is nothing to compare with");
        presence.saw(3);
        presence.saw(9);
        assert!(presence.check(|lba| if lba == 3 { Ok(()) } else { Err(Error::other("bad")) }).is_ok());
        assert!(matches!(presence.check(|_| Err(Error::other("bad"))), Err(Error::NoDisc)));
    }
}
