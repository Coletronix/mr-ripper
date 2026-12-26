use crate::{Error, Result};
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};

pub trait ReadSeek: Read + Seek + Send {}
impl<T: Read + Seek + Send> ReadSeek for T {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
}

/// A run of consecutive sectors holding part of a file. All but the last extent hold whole sectors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Extent {
    pub lba: u64,
    pub bytes: u64,
}

/// A disc's file system: UDF or ISO 9660 from sectors, or a plain folder holding a disc copy.
/// Paths are `/`-separated, relative to the disc root, and matched without regard to case.
pub trait DiscFs: Send {
    fn volume_label(&self) -> String;
    fn list(&mut self, dir: &str) -> Result<Vec<DirEntry>>;
    fn size(&mut self, path: &str) -> Result<u64>;
    fn open(&mut self, path: &str) -> Result<Box<dyn ReadSeek>>;
    /// Where the file lies on the disc; `None` when the source has no sectors (a folder).
    fn extents(&mut self, path: &str) -> Result<Option<Vec<Extent>>>;

    fn read(&mut self, path: &str) -> Result<Vec<u8>> {
        let mut data = Vec::new();
        self.open(path)?.read_to_end(&mut data)?;
        Ok(data)
    }
    fn exists(&mut self, path: &str) -> bool {
        self.size(path).is_ok() || self.list(path).is_ok()
    }
}

/// A folder that holds `VIDEO_TS` or `BDMV`.
pub struct FolderFs {
    root: PathBuf,
}

impl FolderFs {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }
    pub fn resolve(&self, path: &str) -> Result<PathBuf> {
        let mut at = self.root.clone();
        for part in path.split('/').filter(|p| !p.is_empty() && *p != ".") {
            if part == ".." {
                return Err(Error::NotFound(path.to_owned()));
            }
            let direct = at.join(part);
            at = if direct.exists() {
                direct
            } else {
                std::fs::read_dir(&at)
                    .ok()
                    .and_then(|dir| dir.flatten().find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(part)))
                    .map(|e| e.path())
                    .ok_or_else(|| Error::NotFound(path.to_owned()))?
            };
        }
        Ok(at)
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
}

impl DiscFs for FolderFs {
    fn volume_label(&self) -> String {
        self.root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }
    fn list(&mut self, dir: &str) -> Result<Vec<DirEntry>> {
        let mut entries: Vec<DirEntry> = std::fs::read_dir(self.resolve(dir)?)?
            .flatten()
            .filter_map(|e| {
                let meta = e.metadata().ok()?;
                Some(DirEntry { name: e.file_name().to_string_lossy().into_owned(), is_dir: meta.is_dir(), size: meta.len() })
            })
            .collect();
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(entries)
    }
    fn size(&mut self, path: &str) -> Result<u64> {
        let meta = std::fs::metadata(self.resolve(path)?)?;
        if meta.is_file() { Ok(meta.len()) } else { Err(Error::NotFound(path.to_owned())) }
    }
    fn open(&mut self, path: &str) -> Result<Box<dyn ReadSeek>> {
        Ok(Box::new(std::fs::File::open(self.resolve(path)?)?))
    }
    fn extents(&mut self, _: &str) -> Result<Option<Vec<Extent>>> {
        Ok(None)
    }
}
