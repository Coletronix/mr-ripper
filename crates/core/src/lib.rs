//! The shared model of Mr. Ripper: what a disc is, what can be ripped from it, and the small
//! traits the backends meet at. No I/O policy and no platform code lives here.

pub mod cancel;
pub mod cd;
pub mod error;
pub mod event;
pub mod fs;
pub mod lang;
pub mod media;
pub mod sector;

pub use cd::{C2_BYTES, CD_SECTOR, CdAudio, CdDrive, Toc, TocEntry};
pub use cancel::CancelToken;
pub use error::{Error, Result};
pub use event::{Event, EventSink, LogLevel, NullSink, Progress, SpeedEma};
pub use fs::{DirEntry, DiscFs, Extent, FolderFs, ReadSeek};
pub use media::*;
pub use sector::{FileSectorReader, Presence, SECTOR, SectorReader};
