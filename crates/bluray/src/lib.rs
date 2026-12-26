//! Blu-ray and Ultra HD (4K) disc structure parsing, title copying, and runtime `libbluray`
//! access.

pub mod clpi;
pub mod crypto;
pub mod index;
pub mod libbluray;
pub mod meta;
pub mod mpls;
pub mod ts;

mod parse;
#[cfg(test)]
mod tests;

pub use crypto::{ALIGNED_UNIT, ClipSource, PACKET_188, PACKET_192, PlainClips, is_encrypted};
pub use libbluray::{LibBlurayClips, libbluray_available, open_libbluray};
pub use ts::CopyStats;

use clpi::ClipInfoFile;
use index::IndexBdmv;
use mpls::{MarkType, Playlist, StreamRole};
use mrr_core::{CancelToken, DiscFs, Error, EventSink, Extent, Result, Stream, StreamKind, Title};
use parse::{
    audio_channels_layout, audio_sample_rate, duration_45k, hdr_label, stream_kind_and_codec,
    ticks_45k_to_duration, video_aspect, video_dimensions, video_frame_rate,
};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::time::Duration;
use ts::{PmtStream, byte_range_to_regions, remux_playlist};

/// Per-clip metadata gathered during [`scan`] (CLPI, byte length, and disc extents).
#[derive(Clone, Debug, Default)]
pub(crate) struct ClipMetadata {
    pub(crate) clpi: Option<ClipInfoFile>,
    pub(crate) size_bytes: Option<u64>,
    pub(crate) extents: Option<Vec<Extent>>,
}

/// Internal per-title playlist metadata retained inside [`BdScan`] for [`BdScan::copy_title`].
#[derive(Clone, Debug)]
struct ScannedPlaylist {
    playlist: Playlist,
    pmt_streams: Vec<PmtStream>,
    pcr_pid: u16,
    primary_video_pid: Option<u16>,
    total_bytes: u64,
}

/// Result of scanning a Blu-ray or Ultra HD disc/folder.
#[derive(Clone, Debug)]
pub struct BdScan {
    pub titles: Vec<Title>,
    /// True for Ultra HD (4K) Blu-ray discs (`index.bdmv` version `0300`).
    pub uhd: bool,
    /// Disc title parsed from `BDMV/META/DL/bdmt_*.xml`, if present.
    pub meta_title: Option<String>,
    /// Parsed `BDMV/index.bdmv`, if present.
    pub index: Option<IndexBdmv>,
    playlists: HashMap<u32, ScannedPlaylist>,
    clips: HashMap<String, ClipMetadata>,
}

impl BdScan {
    /// Copy title `id` as a continuous 188-byte-packet MPEG-2 Transport Stream.
    pub fn copy_title(
        &self,
        id: u32,
        clips: &mut dyn ClipSource,
        out: &mut dyn Write,
        sink: &dyn EventSink,
        cancel: &CancelToken,
    ) -> Result<CopyStats> {
        let entry = self
            .playlists
            .get(&id)
            .ok_or_else(|| Error::NotFound(format!("Blu-ray title id {id}")))?;
        remux_playlist(
            &entry.playlist,
            &entry.pmt_streams,
            entry.pcr_pid,
            entry.primary_video_pid,
            entry.total_bytes,
            &self.clips,
            clips,
            out,
            sink,
            cancel,
        )
    }
}

/// Scan a Blu-ray or UHD filesystem (`BDMV/` layout) and return discovered titles and metadata.
pub fn scan(fs: &mut dyn DiscFs) -> Result<BdScan> {
    let index_bytes = match fs.read("BDMV/index.bdmv") {
        Ok(b) => Some(b),
        Err(Error::NotFound(_)) => fs.read("BDMV/BACKUP/index.bdmv").ok(),
        Err(e) => return Err(e),
    };
    let index = match index_bytes {
        Some(ref bytes) => Some(index::parse_index(bytes)?),
        None => None,
    };

    let (playlist_dir, entries) = match fs.list("BDMV/PLAYLIST") {
        Ok(list) => ("BDMV/PLAYLIST", list),
        Err(Error::NotFound(_)) => match fs.list("BDMV/BACKUP/PLAYLIST") {
            Ok(list) => ("BDMV/BACKUP/PLAYLIST", list),
            Err(_) if index.is_none() => return Err(Error::NotFound("BDMV/index.bdmv".to_owned())),
            Err(e) => return Err(e),
        },
        Err(e) => return Err(e),
    };

    let meta_title = meta::read_meta_title(fs);

    let mut mpls_files: Vec<String> = entries
        .into_iter()
        .filter(|e| !e.is_dir && e.name.to_ascii_lowercase().ends_with(".mpls"))
        .map(|e| e.name)
        .collect();
    mpls_files.sort();

    let mut clips_cache: HashMap<String, ClipMetadata> = HashMap::new();
    let mut titles = Vec::new();
    let mut playlists = HashMap::new();
    let mut used_ids: HashSet<u32> = HashSet::new();
    let mut next_fallback_id = 100_000u32;
    let mut any_uhd_playlist = false;

    for filename in mpls_files {
        let path = format!("{playlist_dir}/{filename}");
        let raw = fs.read(&path)?;
        let pl = match mpls::parse_mpls(&raw) {
            Ok(pl) => pl,
            Err(e) => {
                log::warn!("skipping malformed playlist {filename}: {e}");
                continue;
            }
        };

        if pl.version == "0300" {
            any_uhd_playlist = true;
        }
        if pl.play_items.is_empty() || pl.duration_45k() == 0 || pl.is_looping() {
            continue;
        }

        // Load CLPI, file size, and extents once per referenced clip.
        for item in &pl.play_items {
            if !clips_cache.contains_key(&item.clip_id) {
                let meta = load_clip_metadata(fs, &item.clip_id);
                clips_cache.insert(item.clip_id.clone(), meta);
            }
        }

        let stem = filename
            .get(..filename.len().saturating_sub(5))
            .unwrap_or(&filename);
        let id = match stem.parse::<u32>() {
            Ok(num) if used_ids.insert(num) => num,
            _ => {
                while !used_ids.insert(next_fallback_id) {
                    next_fallback_id += 1;
                }
                let assigned = next_fallback_id;
                next_fallback_id += 1;
                assigned
            }
        };

        let (title, scanned) = build_title(id, stem, &filename, &pl, &clips_cache);
        titles.push(title);
        playlists.insert(id, scanned);
    }

    titles.sort_by_key(|t| t.id);

    let uhd = match &index {
        Some(idx) => idx.is_uhd(),
        None => any_uhd_playlist,
    };

    Ok(BdScan {
        titles,
        uhd,
        meta_title,
        index,
        playlists,
        clips: clips_cache,
    })
}

fn load_clip_metadata(fs: &mut dyn DiscFs, clip_id: &str) -> ClipMetadata {
    let clpi_path = format!("BDMV/CLIPINF/{clip_id}.clpi");
    let clpi_backup = format!("BDMV/BACKUP/CLIPINF/{clip_id}.clpi");
    let clpi = fs
        .read(&clpi_path)
        .or_else(|_| fs.read(&clpi_backup))
        .ok()
        .and_then(|bytes| clpi::parse_clpi(&bytes).ok());

    let m2ts_path = format!("BDMV/STREAM/{clip_id}.m2ts");
    let size_bytes = fs.size(&m2ts_path).ok().or_else(|| {
        clpi.as_ref()
            .filter(|c| c.clip.num_source_packets > 0)
            .map(|c| u64::from(c.clip.num_source_packets) * PACKET_192 as u64)
    });
    let extents = fs.extents(&m2ts_path).ok().flatten();

    ClipMetadata {
        clpi,
        size_bytes,
        extents,
    }
}

fn build_title(
    id: u32,
    stem: &str,
    filename: &str,
    pl: &Playlist,
    clips: &HashMap<String, ClipMetadata>,
) -> (Title, ScannedPlaylist) {
    let duration = ticks_45k_to_duration(pl.duration_45k());
    let chapters = build_chapters(pl);
    let segments = pl
        .play_items
        .iter()
        .map(|item| item.clip_id.as_str())
        .collect::<Vec<_>>()
        .join(",");

    let (streams, pmt_streams, primary_video_pid) = build_streams(pl, clips);

    // Pick PCR PID from the first PlayItem's CLPI STC sequence if available.
    let pcr_pid = pl
        .play_items
        .first()
        .and_then(|item| {
            clips
                .get(&item.clip_id)
                .and_then(|m| m.clpi.as_ref())
                .and_then(|c| c.pcr_pid(item.stc_id))
        })
        .filter(|&pid| pid != 0 && pid != 0x1FFF)
        .or(primary_video_pid)
        .unwrap_or(0x1001);

    let mut total_bytes = 0u64;
    let mut regions: Vec<(u64, u64)> = Vec::new();
    for item in &pl.play_items {
        let meta = clips.get(&item.clip_id);
        let (range_start, range_end) =
            estimate_item_byte_range(item, primary_video_pid, meta);
        total_bytes = total_bytes.saturating_add(range_end.saturating_sub(range_start));
        if let Some(extents) = meta.and_then(|m| m.extents.as_deref()) {
            byte_range_to_regions(extents, range_start, range_end, &mut regions);
        }
    }

    let title = Title {
        id,
        name: format!("Playlist {stem}"),
        origin: filename.to_ascii_lowercase(),
        duration,
        bytes: total_bytes,
        chapters,
        streams,
        segments,
        angle: 1,
        angles: pl.angle_count(),
        main: false,
        reason: String::new(),
        duplicate_of: None,
        regions,
    };

    let scanned = ScannedPlaylist {
        playlist: pl.clone(),
        pmt_streams,
        pcr_pid,
        primary_video_pid,
        total_bytes,
    };

    (title, scanned)
}

fn build_chapters(pl: &Playlist) -> Vec<Duration> {
    // Cumulative 45 kHz start offset for each PlayItem.
    let mut item_starts = Vec::with_capacity(pl.play_items.len());
    let mut acc = 0u64;
    for item in &pl.play_items {
        item_starts.push(acc);
        acc = acc.saturating_add(u64::from(item.duration_45k()));
    }

    let mut chapters: Vec<Duration> = pl
        .marks
        .iter()
        .filter(|m| m.mark_type == MarkType::Entry)
        .filter_map(|m| {
            let idx = m.play_item_id as usize;
            let item = pl.play_items.get(idx)?;
            let item_dur = item.duration_45k();
            let rel = duration_45k(item.in_time, m.time_stamp).min(item_dur);
            let ticks = item_starts[idx].saturating_add(u64::from(rel));
            Some(ticks_45k_to_duration(ticks))
        })
        .collect();

    chapters.sort();
    chapters.dedup();

    if let Some(&first) = chapters.first() {
        if first > Duration::ZERO && first < Duration::from_secs(1) {
            chapters[0] = Duration::ZERO;
        } else if first >= Duration::from_secs(1) {
            chapters.insert(0, Duration::ZERO);
        }
    } else if pl.duration_45k() > 0 {
        chapters.push(Duration::ZERO);
    }

    chapters
}

fn build_streams(
    pl: &Playlist,
    clips: &HashMap<String, ClipMetadata>,
) -> (Vec<Stream>, Vec<PmtStream>, Option<u16>) {
    let mut streams = Vec::new();
    let mut pmt_streams = Vec::new();
    let mut seen_pids = HashSet::new();
    let mut primary_video_pid = None;
    let mut has_default_video = false;
    let mut has_default_audio = false;

    for item in &pl.play_items {
        let clpi = clips.get(&item.clip_id).and_then(|m| m.clpi.as_ref());
        let has_dv_layer = !item.stn.dv.is_empty();

        for (s, role) in item.stn.media_streams() {
            if s.pid == 0 || !seen_pids.insert(s.pid) {
                continue;
            }
            let Some((kind, codec)) = stream_kind_and_codec(s.coding_type) else {
                continue;
            };

            let clpi_stream = clpi.and_then(|c| c.program_stream(s.pid));

            let language = if !s.lang.is_empty() {
                s.lang.clone()
            } else {
                clpi_stream.map(|cs| cs.lang.clone()).unwrap_or_default()
            };
            let raw_lang = if s.raw_lang.iter().all(|b| b.is_ascii_alphabetic()) {
                s.raw_lang
            } else {
                clpi_stream.map_or([0; 3], |cs| cs.raw_lang)
            };

            let mut out = Stream {
                index: streams.len() as u32,
                kind,
                id: u32::from(s.pid),
                codec: codec.to_owned(),
                language,
                ..Stream::default()
            };

            match kind {
                StreamKind::Video => {
                    let format = if s.format != 0 {
                        s.format
                    } else {
                        clpi_stream.map_or(0, |cs| cs.format)
                    };
                    let rate = if s.rate != 0 {
                        s.rate
                    } else {
                        clpi_stream.map_or(0, |cs| cs.rate)
                    };
                    let (w, h) = video_dimensions(format);
                    out.width = w;
                    out.height = h;
                    out.frame_rate = video_frame_rate(rate);
                    let aspect_code = clpi_stream.map_or(0, |cs| cs.aspect);
                    out.aspect = video_aspect(aspect_code, h).to_owned();

                    if s.coding_type == 0x24 {
                        let dr = if s.dynamic_range_type != 0 {
                            s.dynamic_range_type
                        } else {
                            clpi_stream.map_or(0, |cs| cs.dynamic_range_type)
                        };
                        let hdr_plus =
                            s.hdr_plus_flag || clpi_stream.is_some_and(|cs| cs.hdr_plus_flag);
                        let is_primary = role == StreamRole::PrimaryVideo;
                        out.hdr = hdr_label(dr, hdr_plus, is_primary && has_dv_layer).to_owned();
                        let color_space = if s.color_space != 0 {
                            s.color_space
                        } else {
                            clpi_stream.map_or(0, |cs| cs.color_space)
                        };
                        if color_space == 2 && role == StreamRole::PrimaryVideo {
                            out.note = "BT.2020".to_owned();
                        }
                    }

                    match role {
                        StreamRole::PrimaryVideo => {
                            if primary_video_pid.is_none() {
                                primary_video_pid = Some(s.pid);
                            }
                            if !has_default_video {
                                out.default = true;
                                has_default_video = true;
                            }
                        }
                        StreamRole::DolbyVision => {
                            out.hdr = "Dolby Vision".to_owned();
                            out.note = "Dolby Vision enhancement layer".to_owned();
                        }
                        StreamRole::SecondaryVideo => {
                            out.note = "Secondary video".to_owned();
                        }
                        _ => {}
                    }
                    if s.coding_type == 0x20 {
                        out.note = "3D MVC".to_owned();
                    }
                }
                StreamKind::Audio => {
                    let format = if s.format != 0 {
                        s.format
                    } else {
                        clpi_stream.map_or(0, |cs| cs.format)
                    };
                    let rate = if s.rate != 0 {
                        s.rate
                    } else {
                        clpi_stream.map_or(0, |cs| cs.rate)
                    };
                    let (channels, layout) = audio_channels_layout(format);
                    out.channels = channels;
                    // The disc only says "more than stereo", which for these is as often 7.1.
                    let lossless = out.codec.contains("TrueHD") || out.codec.contains("DTS-HD");
                    out.layout = if channels == 6 && lossless { "surround".to_owned() } else { layout.to_owned() };
                    out.sample_rate = audio_sample_rate(rate);

                    if role == StreamRole::SecondaryAudio {
                        out.commentary = true;
                        out.note = "Secondary audio".to_owned();
                    } else if !has_default_audio {
                        out.default = true;
                        has_default_audio = true;
                    }
                }
                StreamKind::Subtitle => {
                    if role == StreamRole::PipSubtitle {
                        out.note = "Secondary subtitle".to_owned();
                    }
                }
            }

            pmt_streams.push(PmtStream {
                pid: s.pid,
                coding_type: s.coding_type,
                lang: raw_lang,
            });
            streams.push(out);
        }
    }

    (streams, pmt_streams, primary_video_pid)
}

/// Estimate the `[start_byte, end_byte)` range of a PlayItem inside its `.m2ts` clip.
fn estimate_item_byte_range(
    item: &mpls::PlayItem,
    primary_video_pid: Option<u16>,
    meta: Option<&ClipMetadata>,
) -> (u64, u64) {
    let Some(meta) = meta else {
        return (0, 0);
    };
    let clip_bytes = meta.size_bytes.unwrap_or(0);
    let total_packets = meta
        .clpi
        .as_ref()
        .map(|c| c.clip.num_source_packets)
        .filter(|&p| p > 0)
        .unwrap_or_else(|| (clip_bytes / PACKET_192 as u64) as u32);

    // 1. Best accuracy: CLPI EP map lookup.
    if let Some(clpi) = meta.clpi.as_ref()
        && let Some((start_spn, end_spn)) = clpi.ep_map.lookup_spn_range(
            primary_video_pid,
            item.in_time,
            item.out_time,
            total_packets,
        )
    {
        let start = u64::from(start_spn) * PACKET_192 as u64;
        let end = (u64::from(end_spn) * PACKET_192 as u64).min(if clip_bytes > 0 {
            clip_bytes
        } else {
            u64::MAX
        });
        return (start.min(end), end);
    }

    // 2. Fallback: proportional fraction of the STC presentation range.
    if clip_bytes > 0
        && let Some(clpi) = meta.clpi.as_ref()
        && let Some(stc) = clpi.stc(item.stc_id)
    {
        let stc_dur = duration_45k(stc.presentation_start_time, stc.presentation_end_time);
        if stc_dur > 0 {
            let rel_in = duration_45k(stc.presentation_start_time, item.in_time).min(stc_dur);
            let rel_out = duration_45k(stc.presentation_start_time, item.out_time).min(stc_dur);
            let start = (u128::from(clip_bytes) * u128::from(rel_in) / u128::from(stc_dur)) as u64;
            let end = (u128::from(clip_bytes) * u128::from(rel_out) / u128::from(stc_dur)) as u64;
            if end > start {
                return (start, end.min(clip_bytes));
            }
        }
    }

    // 3. Last resort: whole clip size.
    (0, clip_bytes)
}
