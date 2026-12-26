//! Secure CD audio ripping, AccurateRip, MusicBrainz, CD-Text, CUE sheets, M3U8 playlists,
//! WAV headers, and extraction logs.

mod crc;
mod ripper;

pub mod accuraterip;
pub mod cdtext;
pub mod cuesheet;
pub mod gaps;
pub mod log;
pub mod m3u8;
pub mod musicbrainz;
pub mod wav;

pub use ripper::{RipMode, RipOptions, RipReport, TrackOutput, TrackResult, disc_tracks, rip};

/// Stereo 16-bit sample frames per Red Book CD audio sector (2352 / 4).
pub const SAMPLES_PER_SECTOR: usize = 588;
/// Bytes per stereo 16-bit PCM sample frame.
pub const BYTES_PER_SAMPLE: usize = 4;
/// Red Book CD audio sample rate in Hz.
pub const SAMPLE_RATE: u32 = 44_100;
/// Red Book CD audio sectors (frames) per second.
pub const SECTORS_PER_SECOND: u32 = 75;

// Deprecated for lacking post-quantum key exchange, which public album data does not need.
#[allow(deprecated)]
pub fn tls() -> ureq::tls::TlsConfig {
    ureq::tls::TlsConfig::builder()
        .unversioned_rustls_crypto_provider(std::sync::Arc::new(rustls::crypto::ring::default_provider()))
        .build()
}
