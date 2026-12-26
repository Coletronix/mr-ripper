//! Remembers the small reads. Looking a path up touches the same few directory sectors over and over, and a drive
//! takes over ten milliseconds for each of them.
use mrr_core::{Result, SECTOR, SectorReader};
use std::collections::VecDeque;

/// Sectors fetched at once; discs are read in sequence, so the neighbours come nearly free.
const BLOCK: u64 = 32;
const BLOCKS: usize = 96;

pub struct Cached {
    inner: Box<dyn SectorReader>,
    /// Most recently used last.
    blocks: VecDeque<(u64, Vec<u8>)>,
}

impl Cached {
    pub fn new(inner: Box<dyn SectorReader>) -> Self {
        Self { inner, blocks: VecDeque::new() }
    }

    fn block(&mut self, index: u64) -> Result<&[u8]> {
        if let Some(at) = self.blocks.iter().position(|b| b.0 == index) {
            let block = self.blocks.remove(at).unwrap_or_default();
            self.blocks.push_back(block);
        } else {
            let first = index * BLOCK;
            let count = BLOCK.min(self.inner.sector_count().saturating_sub(first)) as usize;
            let mut data = vec![0; count * SECTOR];
            self.inner.read_sectors(first, &mut data)?;
            if self.blocks.len() >= BLOCKS {
                self.blocks.pop_front();
            }
            self.blocks.push_back((index, data));
        }
        Ok(self.blocks.back().map_or(&[], |b| &b.1))
    }
}

impl SectorReader for Cached {
    fn sector_count(&self) -> u64 {
        self.inner.sector_count()
    }

    fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
        let count = (buf.len() / SECTOR) as u64;
        // Films stream through in large pieces and would only push the directories out.
        if count == 0 || count >= BLOCK || !buf.len().is_multiple_of(SECTOR) || lba.saturating_add(count) > self.sector_count() {
            return self.inner.read_sectors(lba, buf);
        }
        for index in lba / BLOCK..=(lba + count - 1) / BLOCK {
            let from = lba.max(index * BLOCK);
            let to = (lba + count).min((index + 1) * BLOCK);
            let Ok(block) = self.block(index) else {
                // A neighbour may be the unreadable one.
                return self.inner.read_sectors(lba, buf);
            };
            let start = (from % BLOCK) as usize * SECTOR;
            let bytes = (to - from) as usize * SECTOR;
            let at = (from - lba) as usize * SECTOR;
            let Some(data) = block.get(start..start + bytes) else { return self.inner.read_sectors(lba, buf) };
            buf[at..at + bytes].copy_from_slice(data);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mrr_core::Error;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Disc(Arc<AtomicUsize>);

    impl SectorReader for Disc {
        fn sector_count(&self) -> u64 {
            100
        }
        fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
            self.0.fetch_add(1, Ordering::Relaxed);
            let end = lba + (buf.len() / SECTOR) as u64;
            if end > 100 || (lba..end).contains(&70) {
                return Err(Error::BadSector { lba: 70, reason: "scratch".into() });
            }
            for (i, sector) in buf.as_chunks_mut::<SECTOR>().0.iter_mut().enumerate() {
                sector.fill((lba + i as u64) as u8);
            }
            Ok(())
        }
    }

    #[test]
    fn repeats_are_free_and_scratches_stay_local() {
        let reads = Arc::new(AtomicUsize::new(0));
        let mut disc = Cached::new(Box::new(Disc(reads.clone())));
        let mut sector = [0; SECTOR];
        for lba in [3, 4, 3, 31] {
            disc.read_sectors(lba, &mut sector).unwrap();
            assert_eq!(sector[0], lba as u8);
        }
        assert_eq!(reads.load(Ordering::Relaxed), 1);
        // Over the border of two blocks, and in the short last block.
        let mut few = vec![0; 4 * SECTOR];
        disc.read_sectors(30, &mut few).unwrap();
        assert_eq!([few[0], few[SECTOR], few[2 * SECTOR], few[3 * SECTOR]], [30, 31, 32, 33]);
        disc.read_sectors(99, &mut sector).unwrap();
        assert_eq!(sector[0], 99);
        // Sector 70 is broken; 71 beside it is not.
        assert!(disc.read_sectors(70, &mut sector).is_err());
        disc.read_sectors(71, &mut sector).unwrap();
        assert_eq!(sector[0], 71);
        assert!(disc.read_sectors(100, &mut sector).is_err());
    }
}
