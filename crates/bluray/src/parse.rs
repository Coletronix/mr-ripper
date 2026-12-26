//! Bounds-checked big-endian binary cursor and shared Blu-ray metadata decoders.

use mrr_core::{Error, Result, StreamKind, lang};
use std::time::Duration;

/// Zero-copy bounds-checked big-endian reader over a byte slice.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub(crate) fn pos(&self) -> usize {
        self.pos
    }

    pub(crate) fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    pub(crate) fn seek(&mut self, pos: usize) -> Result<()> {
        if pos > self.data.len() {
            return Err(Error::malformed(format!(
                "seek out of bounds: offset {pos} > len {}",
                self.data.len()
            )));
        }
        self.pos = pos;
        Ok(())
    }

    pub(crate) fn skip(&mut self, n: usize) -> Result<()> {
        let next = self
            .pos
            .checked_add(n)
            .ok_or_else(|| Error::malformed("offset overflow"))?;
        self.seek(next)
    }

    pub(crate) fn read_bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| Error::malformed("offset overflow"))?;
        if end > self.data.len() {
            return Err(Error::malformed(format!(
                "unexpected EOF: need {n} bytes at offset {}, len {}",
                self.pos,
                self.data.len()
            )));
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    pub(crate) fn read_u8(&mut self) -> Result<u8> {
        Ok(self.read_bytes(1)?[0])
    }

    pub(crate) fn read_u16(&mut self) -> Result<u16> {
        let b = self.read_bytes(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    pub(crate) fn read_u32(&mut self) -> Result<u32> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub(crate) fn read_ascii(&mut self, n: usize) -> Result<String> {
        let b = self.read_bytes(n)?;
        let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
        Ok(String::from_utf8_lossy(&b[..end]).into_owned())
    }

    pub(crate) fn subslice(&self, offset: usize, len: usize) -> Result<Reader<'a>> {
        let end = offset
            .checked_add(len)
            .ok_or_else(|| Error::malformed("subslice offset overflow"))?;
        if end > self.data.len() {
            return Err(Error::malformed(format!(
                "subslice out of bounds: {offset}..{end} > len {}",
                self.data.len()
            )));
        }
        Ok(Reader::new(&self.data[offset..end]))
    }
}

/// Convert 45 kHz Blu-ray ticks to a `Duration` without floating-point rounding drift.
pub(crate) fn ticks_45k_to_duration(ticks: u64) -> Duration {
    let nanos = (u128::from(ticks) * 1_000_000_000) / 45_000;
    Duration::from_nanos(nanos.min(u128::from(u64::MAX)) as u64)
}

/// Duration between two 32-bit 45 kHz timestamps, handling 32-bit wraparound safely.
pub(crate) fn duration_45k(in_time: u32, out_time: u32) -> u32 {
    if out_time >= in_time {
        out_time - in_time
    } else if in_time - out_time > 0x8000_0000 {
        out_time.wrapping_sub(in_time)
    } else {
        0
    }
}

/// Normalize a 3-byte disc language code to ISO 639-2 (or empty for unknown/NUL).
pub(crate) fn normalize_lang(raw: &[u8; 3]) -> String {
    if !raw.iter().all(|b| b.is_ascii_alphabetic()) {
        return String::new();
    }
    let code = std::str::from_utf8(raw).unwrap_or("").to_ascii_lowercase();
    if code == "und" {
        return String::new();
    }
    lang::to_639_2(&code)
}

/// Map a Blu-ray `stream_coding_type` byte to `(StreamKind, codec_name)`.
pub(crate) fn stream_kind_and_codec(coding_type: u8) -> Option<(StreamKind, &'static str)> {
    match coding_type {
        0x01 => Some((StreamKind::Video, "MPEG-1")),
        0x02 => Some((StreamKind::Video, "MPEG-2")),
        0x1B | 0x20 => Some((StreamKind::Video, "H.264")),
        0x24 => Some((StreamKind::Video, "HEVC")),
        0xEA => Some((StreamKind::Video, "VC-1")),
        0x03 => Some((StreamKind::Audio, "MPEG-1 Audio")),
        0x04 => Some((StreamKind::Audio, "MPEG-2 Audio")),
        0x80 => Some((StreamKind::Audio, "LPCM")),
        0x81 => Some((StreamKind::Audio, "AC-3")),
        0x82 => Some((StreamKind::Audio, "DTS")),
        0x83 => Some((StreamKind::Audio, "TrueHD")),
        0x84 | 0xA1 => Some((StreamKind::Audio, "E-AC-3")),
        0x85 | 0xA2 => Some((StreamKind::Audio, "DTS-HD HRA")),
        0x86 => Some((StreamKind::Audio, "DTS-HD MA")),
        0x90 => Some((StreamKind::Subtitle, "PGS")),
        0x92 => Some((StreamKind::Subtitle, "TextST")),
        _ => None,
    }
}

/// Video `(width, height)` for a `bd_video_format_e` nibble.
pub(crate) fn video_dimensions(format: u8) -> (u32, u32) {
    match format {
        1 | 3 => (720, 480),
        2 | 7 => (720, 576),
        4 | 6 => (1920, 1080),
        5 => (1280, 720),
        8 => (3840, 2160),
        _ => (0, 0),
    }
}

/// Video frame rate in Hz for a `bd_video_rate_e` nibble.
pub(crate) fn video_frame_rate(rate: u8) -> f64 {
    match rate {
        1 => 24000.0 / 1001.0,
        2 => 24.0,
        3 => 25.0,
        4 => 30000.0 / 1001.0,
        6 => 50.0,
        7 => 60000.0 / 1001.0,
        _ => 0.0,
    }
}

/// Video aspect ratio label from a CLPI `aspect` nibble, falling back to HD 16:9.
pub(crate) fn video_aspect(aspect: u8, height: u32) -> &'static str {
    match aspect {
        2 => "4:3",
        3 => "16:9",
        _ if height >= 720 => "16:9",
        _ => "",
    }
}

/// HDR label for an HEVC stream's `dynamic_range_type` and `hdr_plus_flag`.
pub(crate) fn hdr_label(dynamic_range_type: u8, hdr_plus_flag: bool, has_dv_layer: bool) -> &'static str {
    if has_dv_layer || dynamic_range_type == 2 {
        "Dolby Vision"
    } else if dynamic_range_type == 1 {
        if hdr_plus_flag { "HDR10+" } else { "HDR10" }
    } else {
        ""
    }
}

/// Audio `(channels, layout)` for a `bd_audio_format_e` nibble.
pub(crate) fn audio_channels_layout(format: u8) -> (u8, &'static str) {
    match format {
        1 => (1, "Mono"),
        3 => (2, "Stereo"),
        6 | 12 => (6, "5.1"),
        _ => (0, ""),
    }
}

/// Audio sample rate in Hz for a `bd_audio_rate_e` nibble.
pub(crate) fn audio_sample_rate(rate: u8) -> u32 {
    match rate {
        1 => 48_000,
        4 | 14 => 96_000,
        5 | 12 => 192_000,
        _ => 0,
    }
}
