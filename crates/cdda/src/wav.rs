//! RIFF/WAVE PCM header writer for ripped CD audio (44.1 kHz, 16-bit signed LE, stereo).

use mrr_core::{Error, Result};
use std::io::Write;

use crate::{BYTES_PER_SAMPLE, SAMPLE_RATE};

/// Size of a canonical PCM WAV header in bytes.
pub const HEADER_SIZE: usize = 44;

/// Build a 44-byte RIFF/WAVE header for Red Book CD audio (44.1 kHz, 16-bit, stereo).
pub fn header(pcm_bytes: u32) -> [u8; HEADER_SIZE] {
    header_with_format(2, SAMPLE_RATE, 16, pcm_bytes)
}

/// Build a 44-byte RIFF/WAVE header for `samples` stereo frames of CD audio.
pub fn header_for_samples(samples: u64) -> Result<[u8; HEADER_SIZE]> {
    let pcm_bytes = samples
        .checked_mul(BYTES_PER_SAMPLE as u64)
        .ok_or_else(|| Error::other("WAV audio length overflow"))?;
    let max_data = u64::from(u32::MAX - 36);
    if pcm_bytes > max_data {
        return Err(Error::other("WAV audio exceeds 4 GiB RIFF size limit"));
    }
    Ok(header(pcm_bytes as u32))
}

/// Build a 44-byte PCM RIFF/WAVE header with arbitrary PCM parameters.
pub fn header_with_format(
    channels: u16,
    sample_rate: u32,
    bits_per_sample: u16,
    pcm_bytes: u32,
) -> [u8; HEADER_SIZE] {
    let block_align = channels.saturating_mul(bits_per_sample / 8);
    let byte_rate = sample_rate.saturating_mul(u32::from(block_align));
    let riff_size = 36u32.saturating_add(pcm_bytes);

    let mut buf = [0u8; HEADER_SIZE];
    buf[0..4].copy_from_slice(b"RIFF");
    buf[4..8].copy_from_slice(&riff_size.to_le_bytes());
    buf[8..12].copy_from_slice(b"WAVE");
    buf[12..16].copy_from_slice(b"fmt ");
    buf[16..20].copy_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
    buf[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM format tag
    buf[22..24].copy_from_slice(&channels.to_le_bytes());
    buf[24..28].copy_from_slice(&sample_rate.to_le_bytes());
    buf[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    buf[32..34].copy_from_slice(&block_align.to_le_bytes());
    buf[34..36].copy_from_slice(&bits_per_sample.to_le_bytes());
    buf[36..40].copy_from_slice(b"data");
    buf[40..44].copy_from_slice(&pcm_bytes.to_le_bytes());
    buf
}

/// Write a 44-byte CD audio WAV header for `samples` stereo frames to `out`.
pub fn write_header(out: &mut dyn Write, samples: u64) -> Result<()> {
    let hdr = header_for_samples(samples)?;
    out.write_all(&hdr)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cd_wav_header_fields() {
        let hdr = header_for_samples(588 * 75).unwrap(); // 1 second = 176,400 bytes
        assert_eq!(&hdr[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(hdr[4..8].try_into().unwrap()), 176_400 + 36);
        assert_eq!(&hdr[8..12], b"WAVE");
        assert_eq!(&hdr[12..16], b"fmt ");
        assert_eq!(u32::from_le_bytes(hdr[16..20].try_into().unwrap()), 16);
        assert_eq!(u16::from_le_bytes(hdr[20..22].try_into().unwrap()), 1);
        assert_eq!(u16::from_le_bytes(hdr[22..24].try_into().unwrap()), 2);
        assert_eq!(u32::from_le_bytes(hdr[24..28].try_into().unwrap()), 44_100);
        assert_eq!(u32::from_le_bytes(hdr[28..32].try_into().unwrap()), 176_400);
        assert_eq!(u16::from_le_bytes(hdr[32..34].try_into().unwrap()), 4);
        assert_eq!(u16::from_le_bytes(hdr[34..36].try_into().unwrap()), 16);
        assert_eq!(&hdr[36..40], b"data");
        assert_eq!(u32::from_le_bytes(hdr[40..44].try_into().unwrap()), 176_400);
    }

    #[test]
    fn rejects_over_4gib() {
        assert!(header_for_samples(u64::from(u32::MAX)).is_err());
    }
}
