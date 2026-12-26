//! CD-Text (IEC 60908 Annex J / MMC-3 READ TOC format 5) pack parser.
//!
//! Supports ISO 8859-1 and 7-bit ASCII blocks with full CRC-16 validation and TAB (`0x09`) repeat
//! expansion. MS-JIS (Shift-JIS / double-byte) packs are skipped intentionally because this crate
//! avoids external character-encoding dependencies; when a disc carries both an MS-JIS block and an
//! ISO 8859-1/ASCII block, the supported block is selected automatically.

use std::collections::BTreeMap;

use mrr_core::{Album, Error, Result, TrackMeta};

use crate::crc::crc16_cdtext;

/// Size of one raw CD-Text pack in bytes (4-byte header + 12-byte payload + 2-byte CRC-16).
pub const PACK_SIZE: usize = 18;

const PACK_TITLE: u8 = 0x80;
const PACK_PERFORMER: u8 = 0x81;
const PACK_GENRE: u8 = 0x87;
const PACK_UPC_ISRC: u8 = 0x8E;
const PACK_SIZE_INFO: u8 = 0x8F;

/// Character set declared in a CD-Text block's size-information pack (`0x8F`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Charset {
    Iso8859_1,
    Ascii,
    /// MS-JIS (Shift-JIS). Recognized so it can be skipped cleanly without extra dependencies.
    MsJis,
    Unknown(u8),
}

impl Charset {
    pub fn from_code(code: u8) -> Self {
        match code {
            0x00 => Self::Iso8859_1,
            0x01 => Self::Ascii,
            0x80 => Self::MsJis,
            other => Self::Unknown(other),
        }
    }

    pub fn is_supported(self) -> bool {
        matches!(self, Self::Iso8859_1 | Self::Ascii)
    }
}

/// Compute the 16-bit CD-Text CRC (polynomial 0x1021, init 0x0000, bitwise-inverted output)
/// over the 16-byte header + payload body of a pack.
pub fn crc16(pack_body: &[u8; 16]) -> u16 {
    crc16_cdtext(pack_body)
}

/// Verify the trailing big-endian CRC-16 of an 18-byte CD-Text pack.
pub fn verify_pack_crc(pack: &[u8; PACK_SIZE]) -> bool {
    let body: &[u8; 16] = match pack[..16].try_into() {
        Ok(b) => b,
        Err(_) => return false,
    };
    let stored = u16::from_be_bytes([pack[16], pack[17]]);
    crc16(body) == stored
}

/// Build a valid 18-byte CD-Text pack with its CRC-16 appended.
pub fn encode_pack(header: [u8; 4], payload: [u8; 12]) -> [u8; PACK_SIZE] {
    let mut body = [0u8; 16];
    body[0..4].copy_from_slice(&header);
    body[4..16].copy_from_slice(&payload);
    let crc = crc16(&body);
    let mut pack = [0u8; PACK_SIZE];
    pack[0..16].copy_from_slice(&body);
    pack[16..18].copy_from_slice(&crc.to_be_bytes());
    pack
}

/// Parse raw CD-Text packs (READ TOC format 5 without the 4-byte response header) into an [`Album`].
///
/// Every pack is bounds- and CRC-checked. Returns `Error::Malformed` if the input length is not a
/// multiple of 18 bytes or any pack fails CRC-16 verification.
pub fn parse(raw_packs: &[u8]) -> Result<Album> {
    if raw_packs.is_empty() {
        return Ok(Album::default());
    }
    if !raw_packs.len().is_multiple_of(PACK_SIZE) {
        return Err(Error::malformed(format!(
            "CD-Text data length {} is not a multiple of {PACK_SIZE}",
            raw_packs.len()
        )));
    }

    let mut packs: Vec<&[u8; PACK_SIZE]> = Vec::with_capacity(raw_packs.len() / PACK_SIZE);
    for (idx, pack) in raw_packs.as_chunks::<PACK_SIZE>().0.iter().enumerate() {
        if !verify_pack_crc(pack) {
            return Err(Error::malformed(format!("CD-Text pack {idx} failed CRC-16 check")));
        }
        packs.push(pack);
    }

    // First pass: discover declared charset per block (0..=7) from size-info pack 0.
    // Default per IEC 60908 when no size-info pack is present is ISO 8859-1.
    let mut block_charset = [Charset::Iso8859_1; 8];
    let mut block_has_text = [false; 8];
    for pack in &packs {
        let id1 = pack[0];
        let ext = pack[1] & 0x80 != 0;
        if ext {
            continue;
        }
        let block = ((pack[3] >> 4) & 0x07) as usize;
        if id1 == PACK_SIZE_INFO && (pack[1] & 0x7F) == 0 {
            block_charset[block] = Charset::from_code(pack[4]);
        } else if matches!(id1, PACK_TITLE | PACK_PERFORMER | PACK_GENRE | PACK_UPC_ISRC)
            && (pack[3] & 0x80) == 0
        {
            block_has_text[block] = true;
        }
    }

    // Pick the first block with text in a supported single-byte charset (ISO 8859-1 or ASCII).
    // MS-JIS blocks are skipped so we can still pick a companion English/Latin-1 block if present.
    let Some(selected_block) = (0..8).find(|&b| block_has_text[b] && block_charset[b].is_supported())
    else {
        return Ok(Album::default());
    };
    let charset = block_charset[selected_block];

    let mut titles = TextCollector::default();
    let mut performers = TextCollector::default();
    let mut isrcs = TextCollector::default();
    let mut genre_bytes: Vec<u8> = Vec::new();
    let mut saw_genre = false;

    for pack in &packs {
        let ext = pack[1] & 0x80 != 0;
        let dbcc = pack[3] & 0x80 != 0;
        let block = ((pack[3] >> 4) & 0x07) as usize;
        if ext || dbcc || block != selected_block {
            continue;
        }

        let id1 = pack[0];
        let start_track = pack[1] & 0x7F;
        let char_pos = pack[3] & 0x0F;
        let payload = &pack[4..16];

        match id1 {
            PACK_TITLE => titles.push_pack(start_track, char_pos, payload, charset),
            PACK_PERFORMER => performers.push_pack(start_track, char_pos, payload, charset),
            PACK_UPC_ISRC => isrcs.push_pack(start_track, char_pos, payload, charset),
            PACK_GENRE => {
                if !saw_genre || char_pos == 0 {
                    genre_bytes.clear();
                    saw_genre = true;
                }
                genre_bytes.extend_from_slice(payload);
            }
            _ => {}
        }
    }

    titles.flush(charset);
    performers.flush(charset);
    isrcs.flush(charset);

    let mut album = Album {
        title: titles.fields.remove(&0).unwrap_or_default(),
        artist: performers.fields.remove(&0).unwrap_or_default(),
        barcode: isrcs.fields.remove(&0).unwrap_or_default(),
        genre: parse_genre(&genre_bytes, charset),
        ..Default::default()
    };

    let mut track_nums: BTreeMap<u8, ()> = BTreeMap::new();
    for &t in titles.fields.keys().chain(performers.fields.keys()).chain(isrcs.fields.keys()) {
        if (1..=99).contains(&t) {
            track_nums.insert(t, ());
        }
    }

    for number in track_nums.into_keys() {
        album.tracks.push(TrackMeta {
            number,
            title: titles.fields.remove(&number).unwrap_or_default(),
            artist: performers.fields.remove(&number).unwrap_or_default(),
            isrc: isrcs.fields.remove(&number).unwrap_or_default(),
        });
    }

    Ok(album)
}

#[derive(Default)]
struct TextCollector {
    cur_track: u8,
    buf: Vec<u8>,
    active: bool,
    fields: BTreeMap<u8, String>,
}

impl TextCollector {
    fn push_pack(&mut self, start_track: u8, char_pos: u8, payload: &[u8], charset: Charset) {
        if char_pos == 0 {
            self.flush(charset);
            self.cur_track = start_track;
            self.active = true;
        } else if !self.active {
            self.cur_track = start_track;
            self.active = true;
        }

        for &byte in payload {
            if byte == 0x00 {
                self.finish_field(charset);
                self.cur_track = self.cur_track.saturating_add(1);
            } else {
                self.buf.push(byte);
            }
        }
    }

    fn flush(&mut self, charset: Charset) {
        if self.active && !self.buf.is_empty() {
            self.finish_field(charset);
        }
        self.buf.clear();
        self.active = false;
    }

    fn finish_field(&mut self, charset: Charset) {
        // TAB (0x09) alone means "same value as the previous track" per IEC 60908.
        let value = if self.buf == [0x09] {
            self.cur_track
                .checked_sub(1)
                .and_then(|prev| self.fields.get(&prev).cloned())
                .unwrap_or_default()
        } else {
            decode_bytes(&self.buf, charset)
        };
        self.buf.clear();
        if !value.is_empty() && self.cur_track <= 99 {
            self.fields.insert(self.cur_track, value);
        }
    }
}

fn decode_bytes(bytes: &[u8], charset: Charset) -> String {
    match charset {
        Charset::Iso8859_1 => bytes.iter().map(|&b| char::from(b)).collect(),
        Charset::Ascii => bytes
            .iter()
            .map(|&b| if b < 0x80 { char::from(b) } else { '\u{FFFD}' })
            .collect(),
        Charset::MsJis | Charset::Unknown(_) => String::new(),
    }
}

fn parse_genre(bytes: &[u8], charset: Charset) -> String {
    if bytes.len() < 2 {
        return String::new();
    }
    let code = u16::from_be_bytes([bytes[0], bytes[1]]);
    let tail_end = bytes[2..].iter().position(|&b| b == 0).unwrap_or(bytes.len() - 2);
    let extra = decode_bytes(&bytes[2..2 + tail_end], charset);
    let extra = extra.trim();
    if !extra.is_empty() {
        return extra.to_owned();
    }
    genre_name(code).unwrap_or("").to_owned()
}

fn genre_name(code: u16) -> Option<&'static str> {
    match code {
        2 => Some("Adult Contemporary"),
        3 => Some("Alternative Rock"),
        4 => Some("Children's Music"),
        5 => Some("Classical"),
        6 => Some("Contemporary Christian"),
        7 => Some("Country"),
        8 => Some("Dance"),
        9 => Some("Easy Listening"),
        10 => Some("Erotic"),
        11 => Some("Folk"),
        12 => Some("Gospel"),
        13 => Some("Hip Hop"),
        14 => Some("Jazz"),
        15 => Some("Latin"),
        16 => Some("Musical"),
        17 => Some("New Age"),
        18 => Some("Opera"),
        19 => Some("Operetta"),
        20 => Some("Pop Music"),
        21 => Some("Rap"),
        22 => Some("Reggae"),
        23 => Some("Rock Music"),
        24 => Some("Rhythm & Blues"),
        25 => Some("Sound Effects"),
        26 => Some("Soundtrack"),
        27 => Some("Spoken Word"),
        28 => Some("World Music"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack_stream(id1: u8, block: u8, strings: &[(u8, &[u8])]) -> Vec<u8> {
        let mut raw = Vec::new();
        let mut seq = 0u8;
        let mut payload = [0u8; 12];
        let mut pos = 0usize;
        let mut cur_track = strings.first().map(|s| s.0).unwrap_or(0);
        let mut char_pos = 0u8;
        let mut pack_start_track = cur_track;

        for &(track, text) in strings {
            if track != cur_track {
                // Flush current pack on track jump
                if pos > 0 {
                    let hdr = [id1, pack_start_track, seq, (block << 4) | char_pos.min(15)];
                    raw.extend_from_slice(&encode_pack(hdr, payload));
                    seq = seq.wrapping_add(1);
                    payload = [0u8; 12];
                    pos = 0;
                }
                cur_track = track;
                pack_start_track = track;
                char_pos = 0;
            }
            for &b in text.iter().chain(std::iter::once(&0u8)) {
                payload[pos] = b;
                pos += 1;
                if pos == 12 {
                    let hdr = [id1, pack_start_track, seq, (block << 4) | char_pos.min(15)];
                    raw.extend_from_slice(&encode_pack(hdr, payload));
                    seq = seq.wrapping_add(1);
                    payload = [0u8; 12];
                    pos = 0;
                    if b == 0 {
                        cur_track += 1;
                        pack_start_track = cur_track;
                        char_pos = 0;
                    } else {
                        pack_start_track = cur_track;
                        char_pos = char_pos.saturating_add(1).min(15);
                    }
                } else if b == 0 {
                    cur_track += 1;
                }
            }
        }
        if pos > 0 {
            let hdr = [id1, pack_start_track, seq, (block << 4) | char_pos.min(15)];
            raw.extend_from_slice(&encode_pack(hdr, payload));
        }
        raw
    }

    #[test]
    fn parses_latin1_with_tab_repeat_genre_and_isrc() {
        let mut raw = Vec::new();
        // Size-info pack 0 for block 0: charset 0x00 (ISO 8859-1)
        raw.extend_from_slice(&encode_pack([PACK_SIZE_INFO, 0, 0, 0], [0x00; 12]));
        // Titles (Latin-1 café = 0xE9)
        raw.extend_from_slice(&pack_stream(
            PACK_TITLE,
            0,
            &[(0, b"Caf\xe9 Album"), (1, b"Opening Theme"), (2, b"Second Song")],
        ));
        // Performers with TAB repeat on track 2
        raw.extend_from_slice(&pack_stream(
            PACK_PERFORMER,
            0,
            &[(0, b"Artist Name"), (1, b"Artist Name"), (2, b"\t")],
        ));
        // Barcode (track 0) and ISRC (track 1)
        raw.extend_from_slice(&pack_stream(
            PACK_UPC_ISRC,
            0,
            &[(0, b"0123456789012"), (1, b"USRC17607839")],
        ));
        // Genre code 23 = Rock Music
        let mut gpayload = [0u8; 12];
        gpayload[0..2].copy_from_slice(&23u16.to_be_bytes());
        raw.extend_from_slice(&encode_pack([PACK_GENRE, 0, 0, 0], gpayload));

        let album = parse(&raw).unwrap();
        assert_eq!(album.title, "Café Album");
        assert_eq!(album.artist, "Artist Name");
        assert_eq!(album.barcode, "0123456789012");
        assert_eq!(album.genre, "Rock Music");
        assert_eq!(album.tracks.len(), 2);
        assert_eq!(album.tracks[0].title, "Opening Theme");
        assert_eq!(album.tracks[0].isrc, "USRC17607839");
        assert_eq!(album.tracks[1].title, "Second Song");
        assert_eq!(album.tracks[1].artist, "Artist Name");
    }

    #[test]
    fn skips_ms_jis_block_and_picks_ascii_block() {
        let mut raw = Vec::new();
        // Block 0: MS-JIS (0x80)
        let mut size0 = [0u8; 12];
        size0[0] = 0x80;
        raw.extend_from_slice(&encode_pack([PACK_SIZE_INFO, 0, 0, 0x00], size0));
        raw.extend_from_slice(&encode_pack([PACK_TITLE, 0, 1, 0x80], *b"\x82\xa0\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"));
        // Block 1: ASCII (0x01)
        let mut size1 = [0u8; 12];
        size1[0] = 0x01;
        raw.extend_from_slice(&encode_pack([PACK_SIZE_INFO, 0, 0, 0x10], size1));
        raw.extend_from_slice(&pack_stream(PACK_TITLE, 1, &[(0, b"English Title"), (1, b"Track One")]));

        let album = parse(&raw).unwrap();
        assert_eq!(album.title, "English Title");
        assert_eq!(album.tracks.len(), 1);
        assert_eq!(album.tracks[0].title, "Track One");
    }

    #[test]
    fn rejects_bad_crc_and_truncated_input() {
        assert!(parse(&[0u8; 17]).is_err());
        let mut pack = encode_pack([PACK_TITLE, 0, 0, 0], *b"Hello\0\0\0\0\0\0\0");
        pack[17] ^= 0xFF;
        assert!(parse(&pack).is_err());
    }
}
