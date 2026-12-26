//! UDF 1.02–2.60 and ISO 9660/Joliet file systems over sector readers.

mod cache;
mod iso9660;
mod stream;
mod udf;

use crate::iso9660::IsoFs;
use crate::udf::{UdfFs, UdfMountError};
use mrr_core::{DirEntry, DiscFs, Error, Extent, ReadSeek, Result, SectorReader};
use std::fmt;
use std::sync::{Arc, Mutex};

/// Which file system was mounted from the disc image.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FsKind {
    /// Universal Disk Format (ECMA-167 / OSTA UDF 1.02–2.60).
    Udf,
    /// ISO 9660 with a Joliet Supplementary Volume Descriptor.
    Joliet,
    /// Plain ISO 9660 (ECMA-119).
    Iso9660,
}

impl fmt::Display for FsKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Udf => f.write_str("UDF"),
            Self::Joliet => f.write_str("ISO 9660 (Joliet)"),
            Self::Iso9660 => f.write_str("ISO 9660"),
        }
    }
}

enum Backend {
    Udf(UdfFs),
    Iso(IsoFs),
}

/// A mounted UDF or ISO 9660/Joliet file system backed by a [`SectorReader`].
pub struct ImageFs {
    reader: Arc<Mutex<Box<dyn SectorReader>>>,
    backend: Backend,
}

/// Mount a disc image or block device, preferring UDF over ISO 9660 (and Joliet over plain ISO 9660).
pub fn open(reader: Box<dyn SectorReader>) -> Result<ImageFs> {
    let shared: Arc<Mutex<Box<dyn SectorReader>>> = Arc::new(Mutex::new(Box::new(cache::Cached::new(reader))));

    let udf_err = match UdfFs::mount(Arc::clone(&shared)) {
        Ok(fs) => {
            return Ok(ImageFs {
                reader: shared,
                backend: Backend::Udf(fs),
            });
        }
        Err(UdfMountError::NotUdf) => None,
        Err(UdfMountError::Corrupt(err)) => {
            log::debug!("UDF mount failed after anchor detection: {err}; trying ISO 9660");
            Some(err)
        }
    };

    match IsoFs::mount(Arc::clone(&shared)) {
        Ok(fs) => Ok(ImageFs {
            reader: shared,
            backend: Backend::Iso(fs),
        }),
        Err(iso_err) => {
            if let Some(err) = udf_err {
                Err(err)
            } else {
                Err(Error::malformed(format!(
                    "not a recognized UDF or ISO 9660 image ({iso_err})"
                )))
            }
        }
    }
}

impl ImageFs {
    /// Returns which file system format was mounted.
    pub fn kind(&self) -> FsKind {
        match &self.backend {
            Backend::Udf(_) => FsKind::Udf,
            Backend::Iso(iso) => {
                if iso.is_joliet() {
                    FsKind::Joliet
                } else {
                    FsKind::Iso9660
                }
            }
        }
    }

    /// Returns the BCD UDF revision (e.g. `0x0102`, `0x0250`) when mounted as UDF.
    pub fn udf_revision(&self) -> Option<u16> {
        match &self.backend {
            Backend::Udf(udf) => Some(udf.revision()),
            Backend::Iso(_) => None,
        }
    }

    /// Returns a shared handle to the underlying sector reader.
    pub fn reader(&self) -> Arc<Mutex<Box<dyn SectorReader>>> {
        Arc::clone(&self.reader)
    }
}

impl DiscFs for ImageFs {
    fn volume_label(&self) -> String {
        match &self.backend {
            Backend::Udf(udf) => udf.volume_label(),
            Backend::Iso(iso) => iso.volume_label(),
        }
    }

    fn list(&mut self, dir: &str) -> Result<Vec<DirEntry>> {
        match &mut self.backend {
            Backend::Udf(udf) => udf.list(dir),
            Backend::Iso(iso) => iso.list(dir),
        }
    }

    fn size(&mut self, path: &str) -> Result<u64> {
        match &mut self.backend {
            Backend::Udf(udf) => udf.size(path),
            Backend::Iso(iso) => iso.size(path),
        }
    }

    fn open(&mut self, path: &str) -> Result<Box<dyn ReadSeek>> {
        match &mut self.backend {
            Backend::Udf(udf) => udf.open(path),
            Backend::Iso(iso) => iso.open(path),
        }
    }

    fn extents(&mut self, path: &str) -> Result<Option<Vec<Extent>>> {
        match &mut self.backend {
            Backend::Udf(udf) => udf.extents(path),
            Backend::Iso(iso) => iso.extents(path),
        }
    }
}
