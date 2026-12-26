//! Blu-ray AACS aligned-unit encryption detection and clip stream sources.

use mrr_core::{DiscFs, Error, Result};
use std::io::{self, Read, SeekFrom};

/// Bytes per BDAV `.m2ts` source packet (4-byte TP_extra_header + 188-byte TS packet).
pub const PACKET_192: usize = 192;
/// Bytes per standard MPEG-2 Transport Stream packet.
pub const PACKET_188: usize = 188;
/// Bytes per Blu-ray / AACS aligned unit (32 source packets = 3 logical sectors).
pub const ALIGNED_UNIT: usize = 6144;

/// Sentinel message embedded in `io::Error` when a stream encounters an encrypted unit mid-read,
/// allowing `copy_title` to surface `Error::Protected` cleanly.
pub(crate) const ENCRYPTED_IO_SENTINEL: &str = "mrr-bluray: encrypted aligned unit";

/// Detect whether the first aligned unit (up to 6144 bytes) of a Blu-ray `.m2ts` stream is
/// encrypted.
///
/// In AACS, the first 16 bytes of each 6144-byte aligned unit are unencrypted (including the first
/// packet's 4-byte `TP_extra_header` and `0x47` sync byte), the top 2 bits of byte 0 carry a
/// non-zero `copy_permission_indicator`, and bytes 16..6144 are AES ciphertext so packets 1..31
/// lose their `0x47` sync bytes.
pub fn is_encrypted(first_unit: &[u8]) -> bool {
    if first_unit.len() < 5 {
        return false;
    }
    // Top 2 bits of the aligned unit's first TP_extra_header are the copy_permission_indicator.
    // AACS clears these bits to 00 on unencrypted or decrypted units.
    if (first_unit[0] >> 6) != 0 {
        return true;
    }
    // Even if CPI bits were cleared, encrypted payload after byte 16 breaks packet 1..31 sync bytes.
    let packets = (first_unit.len() / PACKET_192).min(ALIGNED_UNIT / PACKET_192);
    if packets >= 2 && first_unit[4] == 0x47 {
        let subsequent = packets - 1;
        let bad_sync = (1..packets)
            .filter(|&i| first_unit[i * PACKET_192 + 4] != 0x47)
            .count();
        if bad_sync * 2 > subsequent {
            return true;
        }
    }
    false
}

/// Construct a consistent `Error::Protected` with actionable user guidance.
pub(crate) fn protected_error(what: impl Into<String>, detail: Option<&str>) -> Error {
    let guidance = "Install MakeMKV to use it as the reading engine, or configure libaacs with your own key configuration.";
    let hint = match detail {
        Some(msg) if !msg.is_empty() => format!("{msg}. {guidance}"),
        _ => guidance.to_owned(),
    };
    Error::Protected {
        what: what.into(),
        hint,
    }
}

/// Normalize a clip identifier (`"00055"` or `"00055.m2ts"`) to the 5-char stem `"00055"`.
pub(crate) fn clip_stem(name: &str) -> &str {
    let trimmed = name.trim();
    if trimmed.len() > 5 && trimmed[trimmed.len() - 5..].eq_ignore_ascii_case(".m2ts") {
        &trimmed[..trimmed.len() - 5]
    } else {
        trimmed
    }
}

/// Source of decrypted 192-byte Blu-ray `.m2ts` packets for a given clip name (e.g. `"00055"`).
pub trait ClipSource: Send {
    fn open_clip(&mut self, name: &str /* "00055" */) -> Result<Box<dyn Read + Send>>;

    /// Open a clip starting at `byte_offset` (typically aligned to a 192-byte packet boundary).
    /// Implementations backed by seekable files or `libbluray` override this to seek directly.
    fn open_clip_at(&mut self, name: &str, byte_offset: u64) -> Result<Box<dyn Read + Send>> {
        let mut reader = self.open_clip(name)?;
        if byte_offset > 0 {
            skip_bytes(&mut reader, byte_offset)?;
        }
        Ok(reader)
    }
}

/// Unencrypted Blu-ray disc or decrypted folder backup clip source.
///
/// Checks the first aligned unit read from each clip and returns `Error::Protected` if the stream
/// appears encrypted.
pub struct PlainClips(pub Box<dyn DiscFs>);

impl PlainClips {
    pub fn new(fs: Box<dyn DiscFs>) -> Self {
        Self(fs)
    }

    pub fn into_inner(self) -> Box<dyn DiscFs> {
        self.0
    }
}

impl ClipSource for PlainClips {
    fn open_clip(&mut self, name: &str) -> Result<Box<dyn Read + Send>> {
        self.open_clip_at(name, 0)
    }

    fn open_clip_at(&mut self, name: &str, byte_offset: u64) -> Result<Box<dyn Read + Send>> {
        let stem = clip_stem(name);
        let path = format!("BDMV/STREAM/{stem}.m2ts");
        let mut file = self.0.open(&path)?;

        // Align down to a 6144-byte unit boundary so `is_encrypted` checks a true aligned unit.
        let unit_offset = (byte_offset / ALIGNED_UNIT as u64) * ALIGNED_UNIT as u64;
        let skip_in_unit = (byte_offset - unit_offset) as usize;
        if unit_offset > 0 {
            file.seek(SeekFrom::Start(unit_offset))?;
        }

        let mut first_unit = vec![0u8; ALIGNED_UNIT];
        let n = read_up_to(&mut file, &mut first_unit)?;
        first_unit.truncate(n);

        if is_encrypted(&first_unit) {
            return Err(protected_error(
                format!("Blu-ray clip {stem}"),
                Some("Stream appears to be AACS-encrypted"),
            ));
        }

        let start = skip_in_unit.min(first_unit.len());
        Ok(Box::new(PrefixedReader {
            prefix: first_unit,
            pos: start,
            inner: file,
        }))
    }
}

/// Reader that drains an already-read prefix buffer before passing reads directly to `inner`.
struct PrefixedReader<R> {
    prefix: Vec<u8>,
    pos: usize,
    inner: R,
}

impl<R: Read> Read for PrefixedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos < self.prefix.len() {
            let avail = &self.prefix[self.pos..];
            let n = avail.len().min(buf.len());
            buf[..n].copy_from_slice(&avail[..n]);
            self.pos += n;
            return Ok(n);
        }
        self.inner.read(buf)
    }
}

/// Read until `buf` is full or EOF is reached.
pub(crate) fn read_up_to<R: Read + ?Sized>(r: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    let mut total = 0;
    while total < buf.len() {
        match r.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(total)
}

fn skip_bytes<R: Read + ?Sized>(r: &mut R, mut remaining: u64) -> io::Result<()> {
    let mut scratch = [0u8; 32 * 1024];
    while remaining > 0 {
        let want = (remaining as usize).min(scratch.len());
        let n = r.read(&mut scratch[..want])?;
        if n == 0 {
            break;
        }
        remaining -= n as u64;
    }
    Ok(())
}
