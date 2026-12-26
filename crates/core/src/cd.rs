//! What a CD ripper needs from a drive.
use crate::Result;

/// Bytes of audio in a CD sector (588 stereo 16-bit little-endian samples).
pub const CD_SECTOR: usize = 2352;
/// Bytes of C2 error flags per sector: one bit per audio byte.
pub const C2_BYTES: usize = 294;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TocEntry {
    pub number: u8,
    /// The Q sub-channel control nibble: bit 0 pre-emphasis, bit 2 data track.
    pub control: u8,
    /// Zero-based LBA (MSF 00:02:00 is 0).
    pub lba: u32,
}

impl TocEntry {
    pub fn is_audio(&self) -> bool {
        self.control & 4 == 0
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Toc {
    pub entries: Vec<TocEntry>,
    /// Lead-out of the last session.
    pub leadout: u32,
    /// Lead-out of the first session when the disc has more than one (an enhanced CD).
    pub first_session_leadout: Option<u32>,
}

pub struct CdAudio {
    /// `count * CD_SECTOR` bytes, samples little-endian.
    pub pcm: Vec<u8>,
    /// `count * C2_BYTES` bytes when asked for and supported. A set bit marks a suspect byte, most
    /// significant bit first.
    pub c2: Option<Vec<u8>>,
}

pub trait CdDrive: Send {
    /// (vendor, product) as INQUIRY gives them, trimmed.
    fn model(&self) -> (String, String);
    fn toc(&mut self) -> Result<Toc>;
    fn supports_c2(&mut self) -> bool;
    /// Read `count` sectors. `lba` may be negative or past the lead-out when the drive can overread.
    fn read_audio(&mut self, lba: i32, count: u32, c2: bool) -> Result<CdAudio>;
    /// The raw CD-Text packs (READ TOC format 5) without the 4-byte header, if the disc has any.
    fn cd_text(&mut self) -> Result<Option<Vec<u8>>>;
    fn isrc(&mut self, track: u8) -> Result<Option<String>>;
    /// Media catalogue number (barcode).
    fn catalog_number(&mut self) -> Result<Option<String>>;
    /// Multiple of 1x CD speed; `None` is the fastest.
    fn set_speed(&mut self, speed: Option<u32>) -> Result<()>;
}
