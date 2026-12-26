//! What a media file holds, asked of ffprobe.
use crate::tools::{Tool, run_capture};
use mrr_core::{CancelToken, Error, Result, StreamKind, lang};
use serde::Deserialize;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub index: u32,
    pub kind: StreamKind,
    /// The PID or program stream id, when the container has them.
    pub id: Option<u32>,
    pub codec: String,
    pub language: String,
    pub forced: bool,
    pub ten_bit: bool,
    /// "smpte2084", "arib-std-b67"...
    pub transfer: String,
    pub channels: u32,
    /// Whether the track carries Atmos or DTS:X objects.
    pub objects: &'static str,
}

impl Found {
    /// "7.1", as far as the number of channels tells.
    pub fn layout(&self) -> &'static str {
        match self.channels {
            1 => "Mono",
            2 => "Stereo",
            6 => "5.1",
            7 => "6.1",
            8 => "7.1",
            _ => "",
        }
    }
}

#[derive(Deserialize)]
struct Raw {
    #[serde(default)]
    streams: Vec<RawStream>,
}

#[derive(Deserialize)]
struct RawStream {
    index: u32,
    #[serde(default)]
    codec_type: String,
    #[serde(default)]
    codec_name: String,
    id: Option<String>,
    #[serde(default)]
    profile: String,
    #[serde(default)]
    channels: u32,
    #[serde(default)]
    pix_fmt: String,
    #[serde(default)]
    color_transfer: String,
    #[serde(default)]
    disposition: HashMap<String, u8>,
    #[serde(default)]
    tags: HashMap<String, String>,
}

fn parse(json: &str) -> Result<Vec<Found>> {
    let raw: Raw = serde_json::from_str(json).map_err(|e| Error::malformed(format!("ffprobe output: {e}")))?;
    Ok(raw
        .streams
        .into_iter()
        .filter_map(|s| {
            let kind = match s.codec_type.as_str() {
                "video" if s.disposition.get("attached_pic").copied().unwrap_or(0) == 0 => StreamKind::Video,
                "audio" => StreamKind::Audio,
                "subtitle" => StreamKind::Subtitle,
                _ => return None,
            };
            let tag = |name: &str| s.tags.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str()).unwrap_or("");
            Some(Found {
                index: s.index,
                kind,
                id: s.id.as_deref().and_then(|id| u32::from_str_radix(id.trim_start_matches("0x"), 16).ok()),
                codec: s.codec_name.clone(),
                language: if tag("language").is_empty() { String::new() } else { lang::to_639_2(tag("language")) },
                forced: s.disposition.get("forced").copied().unwrap_or(0) == 1 || tag("title").to_lowercase().contains("forced"),
                ten_bit: s.pix_fmt.contains("10"),
                transfer: s.color_transfer.clone(),
                channels: s.channels,
                objects: match s.profile.as_str() {
                    p if p.contains("Atmos") => "Atmos",
                    p if p.contains("DTS:X") => "DTS:X",
                    _ => "",
                },
            })
        })
        .collect())
}

pub fn streams(ffprobe: &Tool, path: &Path, cancel: &CancelToken) -> Result<Vec<Found>> {
    let mut args: Vec<OsString> =
        ["-v", "error", "-analyzeduration", "100M", "-probesize", "100M", "-print_format", "json", "-show_streams"].map(OsString::from).into();
    args.push(path.into());
    let output = run_capture(&ffprobe.path, &args, cancel, Some(Duration::from_secs(180)))?;
    if !output.status.success() {
        return Err(Error::other(format!("ffprobe could not read {}: {}", path.display(), output.stderr_tail.join(" "))));
    }
    parse(&output.stdout.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_ids_languages_and_flags() {
        let found = parse(
            r#"{"streams":[
              {"index":0,"codec_type":"video","codec_name":"hevc","id":"0x1011","pix_fmt":"yuv420p10le","color_transfer":"smpte2084"},
              {"index":1,"codec_type":"audio","codec_name":"truehd","id":"0x1100","channels":8,"profile":"Dolby TrueHD + Dolby Atmos","tags":{"language":"fre"}},
              {"index":2,"codec_type":"subtitle","codec_name":"hdmv_pgs_subtitle","disposition":{"forced":1},"tags":{"LANGUAGE":"eng"}},
              {"index":3,"codec_type":"data"},
              {"index":4,"codec_type":"video","codec_name":"mjpeg","disposition":{"attached_pic":1}}]}"#,
        )
        .unwrap();
        assert_eq!(found.len(), 3);
        assert_eq!((found[0].id, found[0].ten_bit, found[0].transfer.as_str()), (Some(0x1011), true, "smpte2084"));
        assert_eq!(found[1].language, lang::to_639_2("fra"));
        assert_eq!((found[1].layout(), found[1].objects), ("7.1", "Atmos"));
        assert!(found[2].forced);
    }
}
