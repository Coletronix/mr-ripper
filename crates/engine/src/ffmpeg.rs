//! FFmpeg remuxing, video encoding (software + probed hardware encoders), audio encoding,
//! FFMETADATA chapter generation, crop detection, and `-progress pipe:1` parsing.

use crate::tools::{Tool, format_stderr_tail, part_path, promote_part_file, run_capture, run_streaming};
use mrr_core::lang;
use mrr_core::{CancelToken, Error, Event, EventSink, NullSink, Progress, Result, SpeedEma, StreamKind};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// An external VobSub track (`.idx` paired with `.sub`) to mux alongside the main input.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VobSubInput {
    pub idx_path: PathBuf,
    pub language: String,
    pub title: Option<String>,
    pub default: bool,
    pub forced: bool,
}

/// A chapter mark written via an FFMETADATA1 sidecar file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chapter {
    pub start: Duration,
    pub end: Option<Duration>,
    pub title: Option<String>,
}

/// A selected stream from the primary input, with its target language, disposition, and title.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamSpec {
    /// Zero-based stream index within input 0 (used when `map` is `None`).
    pub index: u32,
    pub kind: StreamKind,
    /// Optional explicit ffmpeg `-map` selector such as `"0:v:0"`, `"0:a:1"`, or `"0:i:0x1100"`.
    pub map: Option<String>,
    /// Source codec label ("H.264", "HEVC", "VC-1", "MPEG-2", "AC-3", "LPCM", "PGS", "VobSub"...).
    pub codec: String,
    /// Audio sample bit depth for LPCM streams (16 or 24).
    pub bits: u8,
    /// ISO 639 code (normalised to 639-2/B for Matroska/MP4).
    pub language: String,
    pub default: bool,
    pub forced: bool,
    pub commentary: bool,
    pub title: Option<String>,
}

/// How raw DVD/Blu-ray LPCM streams (`pcm_dvd` / `pcm_bluray`) are stored when remuxing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LpcmMode {
    /// Convert packed DVD/BD LPCM to standard little-endian `pcm_s16le` or `pcm_s24le`.
    #[default]
    Pcm,
    /// Losslessly compress LPCM to FLAC.
    Flac,
    /// Stream-copy as-is.
    Copy,
}

/// Static HDR10 colour and mastering display metadata preserved when encoding HEVC or AV1.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HdrMetadata {
    pub color_primaries: Option<String>,
    pub color_trc: Option<String>,
    pub colorspace: Option<String>,
    /// Mastering display primaries/luminance, e.g.
    /// `"G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1)"`.
    pub master_display: Option<String>,
    /// Content light levels `"MaxCLL,MaxFALL"`, e.g. `"1000,400"`.
    pub max_cll: Option<String>,
}

impl HdrMetadata {
    pub fn hdr10_default() -> Self {
        Self {
            color_primaries: Some("bt2020".to_owned()),
            color_trc: Some("smpte2084".to_owned()),
            colorspace: Some("bt2020nc".to_owned()),
            master_display: None,
            max_cll: None,
        }
    }
}

/// Parameters shared by [`remux`] and [`encode`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MuxJob {
    pub input: PathBuf,
    pub vobsubs: Vec<VobSubInput>,
    pub chapters: Vec<Chapter>,
    pub streams: Vec<StreamSpec>,
    pub output: PathBuf,
    pub title: Option<String>,
    pub tags: BTreeMap<String, String>,
    /// Expected total runtime for accurate `Event::Progress` fractions.
    pub duration: Option<Duration>,
    /// How to handle DVD/Blu-ray LPCM during remux or audio copy.
    pub lpcm_mode: LpcmMode,
    /// Force `-fflags +genpts` (also enabled automatically for `.vob`/`.mpg`/`.ts`/`.m2ts`).
    pub genpts: bool,
    /// Optional HDR10 metadata to preserve during HEVC/AV1 encoding.
    pub hdr: Option<HdrMetadata>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VideoCodec {
    #[default]
    H264,
    Hevc,
    Av1,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EncoderBackend {
    #[default]
    Auto,
    Software,
    Nvenc,
    Qsv,
    Vaapi,
    Amf,
    VideoToolbox,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioTranscode {
    #[default]
    Copy,
    Aac { bitrate_kbps: u32 },
    Opus { bitrate_kbps: u32 },
    Flac,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoPreset {
    pub codec: VideoCodec,
    pub backend: EncoderBackend,
    /// Constant-quality target (CRF/CQ/QP; typical values: 18-22 for H.264, 20-24 for HEVC, 26-32 for AV1).
    pub quality: u8,
    /// Preset speed ("slow", "medium", "fast", or SVT-AV1 numeric preset "4"-"10").
    pub speed: String,
    /// Encode in 10-bit (used for HDR10 and optionally for HEVC/AV1 banding reduction).
    pub ten_bit: bool,
    /// Preserve HDR10 metadata on HEVC / AV1 outputs.
    pub preserve_hdr10: bool,
    /// Deinterlace interlaced frames only via `bwdif=mode=send_frame:parity=auto:deint=interlaced`.
    pub deinterlace: bool,
    /// Probe black bars with `cropdetect` and crop them automatically (useful for DVDs).
    pub auto_crop: bool,
    pub audio: AudioTranscode,
}

impl Default for VideoPreset {
    fn default() -> Self {
        Self {
            codec: VideoCodec::H264,
            backend: EncoderBackend::Auto,
            quality: 20,
            speed: "medium".to_owned(),
            ten_bit: false,
            preserve_hdr10: true,
            deinterlace: false,
            auto_crop: false,
            audio: AudioTranscode::Copy,
        }
    }
}

/// Output format for standalone audio encoding ([`encode_audio`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioFormat {
    Flac { compression: u8 },
    Alac,
    Wav,
    /// VBR quality 0 (best) to 9 (smallest), passed as `-q:a`.
    Mp3 { quality: u8 },
    Aac { bitrate_kbps: u32 },
    Opus { bitrate_kbps: u32 },
}

/// A video encoder selected and verified by a real 1-second test encode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectedEncoder {
    pub codec: VideoCodec,
    pub backend: EncoderBackend,
    pub name: &'static str,
    pub vaapi_device: Option<PathBuf>,
}

/// Crop rectangle returned by [`detect_crop`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CropRect {
    pub width: u32,
    pub height: u32,
    pub x: u32,
    pub y: u32,
}

impl CropRect {
    pub fn as_filter(&self) -> String {
        format!("crop={}:{}:{}:{}", self.width, self.height, self.x, self.y)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OutputContainer {
    Matroska,
    Mp4,
}

impl OutputContainer {
    fn from_path(path: &Path) -> Self {
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "mp4" | "m4v" | "mov" => Self::Mp4,
            _ => Self::Matroska,
        }
    }

    fn muxer_name(self) -> &'static str {
        match self {
            Self::Matroska => "matroska",
            Self::Mp4 => "mp4",
        }
    }
}

/// Losslessly remux selected video, audio, subtitle, VobSub, and chapter streams into MKV (or MP4).
///
/// Writes to `<output>.part` first and renames to `<output>` on completion; removes the `.part`
/// file on failure or cancellation.
pub fn remux(tool: &Tool, job: &MuxJob, sink: &dyn EventSink, cancel: &CancelToken) -> Result<()> {
    cancel.check()?;
    ensure_parent_dir(&job.output)?;

    let container = OutputContainer::from_path(&job.output);
    let part = part_path(&job.output);
    let _ = std::fs::remove_file(&part);

    let meta_guard = write_temp_ffmetadata(job)?;
    let args = build_remux_args(
        job,
        container,
        meta_guard.as_ref().map(TempFileGuard::path),
        &part,
        sink,
    );

    run_ffmpeg_job(tool, &args, &part, &job.output, job.duration, sink, cancel)
}

/// Encode video (and optionally audio) according to `preset`, probing encoders with a real
/// one-second test encode, preserving HDR10 metadata on HEVC/AV1, and supporting optional
/// `bwdif` deinterlacing and automatic crop detection.
pub fn encode(
    tool: &Tool,
    job: &MuxJob,
    preset: &VideoPreset,
    sink: &dyn EventSink,
    cancel: &CancelToken,
) -> Result<()> {
    cancel.check()?;
    ensure_parent_dir(&job.output)?;

    let hdr_active = preset.preserve_hdr10
        && job.hdr.is_some()
        && matches!(preset.codec, VideoCodec::Hevc | VideoCodec::Av1);
    let ten_bit = preset.ten_bit || hdr_active;

    let selected = select_encoder(tool, preset.codec, preset.backend, ten_bit)?;
    sink.info(&format!("Selected video encoder: {}", selected.name));

    let crop = if preset.auto_crop {
        sink.send(Event::Step { name: "Detecting black bars".to_owned() });
        detect_crop(tool, &job.input, job.duration, cancel)?
    } else {
        None
    };

    let container = OutputContainer::from_path(&job.output);
    let part = part_path(&job.output);
    let _ = std::fs::remove_file(&part);

    let meta_guard = write_temp_ffmetadata(job)?;
    let args = build_encode_args(
        job,
        preset,
        &selected,
        ten_bit,
        hdr_active,
        crop,
        container,
        meta_guard.as_ref().map(TempFileGuard::path),
        &part,
        sink,
    );

    run_ffmpeg_job(tool, &args, &part, &job.output, job.duration, sink, cancel)
}

/// Encode a single audio file (e.g. a ripped CD track) to FLAC, ALAC, WAV, MP3, AAC, or Opus,
/// writing tags and optional embedded cover art (JPEG/PNG).
pub fn encode_audio(
    tool: &Tool,
    input: &Path,
    format: &AudioFormat,
    tags: &BTreeMap<String, String>,
    cover: Option<&[u8]>,
    output: &Path,
) -> Result<()> {
    encode_audio_with_progress(
        tool,
        input,
        format,
        tags,
        cover,
        output,
        &NullSink,
        &CancelToken::new(),
    )
}

/// Cancellable, progress-reporting variant of [`encode_audio`].
#[allow(clippy::too_many_arguments)]
pub fn encode_audio_with_progress(
    tool: &Tool,
    input: &Path,
    format: &AudioFormat,
    tags: &BTreeMap<String, String>,
    cover: Option<&[u8]>,
    output: &Path,
    sink: &dyn EventSink,
    cancel: &CancelToken,
) -> Result<()> {
    cancel.check()?;
    ensure_parent_dir(output)?;

    let part = part_path(output);
    let _ = std::fs::remove_file(&part);

    let cover_guard = if supports_attached_cover(format) {
        match cover {
            Some(bytes) if !bytes.is_empty() => Some(write_temp_cover(bytes)?),
            _ => None,
        }
    } else {
        None
    };

    let args = build_audio_args(
        input,
        format,
        tags,
        cover_guard.as_ref().map(TempFileGuard::path),
        &part,
    );

    run_ffmpeg_job(tool, &args, &part, output, None, sink, cancel)
}

/// Probe whether `encoder` can complete a real 1-second test encode on this machine.
/// Results are cached per `(ffmpeg_path, encoder, ten_bit)`.
pub fn probe_encoder(tool: &Tool, encoder: &str, ten_bit: bool) -> bool {
    probe_encoder_with_vaapi(tool, encoder, ten_bit, None)
}

fn probe_encoder_with_vaapi(
    tool: &Tool,
    encoder: &str,
    ten_bit: bool,
    vaapi_device: Option<&Path>,
) -> bool {
    type ProbeCache = Mutex<HashMap<(PathBuf, String, bool), bool>>;
    static CACHE: OnceLock<ProbeCache> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = (tool.path.clone(), encoder.to_owned(), ten_bit);
    if let Ok(guard) = cache.lock()
        && let Some(&cached) = guard.get(&key)
    {
        return cached;
    }

    let ok = run_one_second_probe(tool, encoder, ten_bit, vaapi_device);
    if let Ok(mut guard) = cache.lock() {
        guard.insert(key, ok);
    }
    ok
}

fn run_one_second_probe(
    tool: &Tool,
    encoder: &str,
    ten_bit: bool,
    vaapi_device: Option<&Path>,
) -> bool {
    let mut args = vec![
        OsString::from("-nostdin"),
        OsString::from("-hide_banner"),
        OsString::from("-loglevel"),
        OsString::from("error"),
    ];

    let is_vaapi = encoder.ends_with("_vaapi");
    if is_vaapi {
        let dev = vaapi_device.unwrap_or_else(|| Path::new("/dev/dri/renderD128"));
        if !dev.exists() {
            return false;
        }
        args.push(OsString::from("-vaapi_device"));
        args.push(dev.as_os_str().to_os_string());
    }

    args.extend([
        OsString::from("-f"),
        OsString::from("lavfi"),
        OsString::from("-i"),
        OsString::from("color=c=black:s=256x256:r=24:d=1"),
    ]);

    if is_vaapi {
        let fmt = if ten_bit { "p010" } else { "nv12" };
        args.push(OsString::from("-vf"));
        args.push(OsString::from(format!("format={fmt},hwupload")));
    } else if ten_bit {
        let fmt = if encoder.ends_with("_nvenc")
            || encoder.ends_with("_qsv")
            || encoder.ends_with("_amf")
            || encoder.ends_with("_videotoolbox")
        {
            "p010le"
        } else {
            "yuv420p10le"
        };
        args.push(OsString::from("-pix_fmt"));
        args.push(OsString::from(fmt));
    }

    args.push(OsString::from("-c:v"));
    args.push(OsString::from(encoder));
    if encoder == "libx264" || encoder == "libx265" {
        args.push(OsString::from("-preset"));
        args.push(OsString::from("ultrafast"));
    } else if encoder == "libsvtav1" {
        args.push(OsString::from("-preset"));
        args.push(OsString::from("10"));
    }
    args.extend([OsString::from("-f"), OsString::from("null"), OsString::from("-")]);

    let cancel = CancelToken::new();
    run_capture(&tool.path, &args, &cancel, Some(Duration::from_secs(10)))
        .is_ok_and(|out| out.status.success())
}

/// Choose a working encoder for `codec` and `preferred` backend via real 1-second test encodes.
pub fn select_encoder(
    tool: &Tool,
    codec: VideoCodec,
    preferred: EncoderBackend,
    ten_bit: bool,
) -> Result<SelectedEncoder> {
    let candidates = encoder_candidates(codec, preferred);
    let vaapi_dev = find_vaapi_device();

    for (backend, name) in candidates {
        let dev = if backend == EncoderBackend::Vaapi { vaapi_dev.as_deref() } else { None };
        if probe_encoder_with_vaapi(tool, name, ten_bit, dev) {
            return Ok(SelectedEncoder {
                codec,
                backend,
                name,
                vaapi_device: dev.map(Path::to_path_buf),
            });
        }
    }

    Err(Error::MissingTool {
        tool: format!("{codec:?} encoder"),
        hint: format!(
            "None of the FFmpeg encoders for {codec:?} passed a test encode with {}",
            tool.path.display()
        ),
    })
}

fn encoder_candidates(
    codec: VideoCodec,
    preferred: EncoderBackend,
) -> Vec<(EncoderBackend, &'static str)> {
    let order: Vec<EncoderBackend> = match preferred {
        EncoderBackend::Auto => auto_backend_order(),
        other => vec![other, EncoderBackend::Software],
    };

    let mut out = Vec::new();
    for backend in order {
        if let Some(name) = encoder_name(codec, backend)
            && !out.iter().any(|(_, n)| *n == name)
        {
            out.push((backend, name));
        }
    }
    out
}

fn auto_backend_order() -> Vec<EncoderBackend> {
    #[cfg(target_os = "macos")]
    {
        vec![EncoderBackend::VideoToolbox, EncoderBackend::Software]
    }
    #[cfg(windows)]
    {
        vec![
            EncoderBackend::Nvenc,
            EncoderBackend::Qsv,
            EncoderBackend::Amf,
            EncoderBackend::Software,
        ]
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        vec![
            EncoderBackend::Nvenc,
            EncoderBackend::Vaapi,
            EncoderBackend::Qsv,
            EncoderBackend::Amf,
            EncoderBackend::Software,
        ]
    }
}

fn encoder_name(codec: VideoCodec, backend: EncoderBackend) -> Option<&'static str> {
    match (codec, backend) {
        (VideoCodec::H264, EncoderBackend::Software) => Some("libx264"),
        (VideoCodec::Hevc, EncoderBackend::Software) => Some("libx265"),
        (VideoCodec::Av1, EncoderBackend::Software) => Some("libsvtav1"),

        (VideoCodec::H264, EncoderBackend::Nvenc) => Some("h264_nvenc"),
        (VideoCodec::Hevc, EncoderBackend::Nvenc) => Some("hevc_nvenc"),
        (VideoCodec::Av1, EncoderBackend::Nvenc) => Some("av1_nvenc"),

        (VideoCodec::H264, EncoderBackend::Qsv) => Some("h264_qsv"),
        (VideoCodec::Hevc, EncoderBackend::Qsv) => Some("hevc_qsv"),
        (VideoCodec::Av1, EncoderBackend::Qsv) => Some("av1_qsv"),

        (VideoCodec::H264, EncoderBackend::Vaapi) => Some("h264_vaapi"),
        (VideoCodec::Hevc, EncoderBackend::Vaapi) => Some("hevc_vaapi"),
        (VideoCodec::Av1, EncoderBackend::Vaapi) => Some("av1_vaapi"),

        (VideoCodec::H264, EncoderBackend::Amf) => Some("h264_amf"),
        (VideoCodec::Hevc, EncoderBackend::Amf) => Some("hevc_amf"),
        (VideoCodec::Av1, EncoderBackend::Amf) => Some("av1_amf"),

        (VideoCodec::H264, EncoderBackend::VideoToolbox) => Some("h264_videotoolbox"),
        (VideoCodec::Hevc, EncoderBackend::VideoToolbox) => Some("hevc_videotoolbox"),
        (VideoCodec::Av1, EncoderBackend::VideoToolbox) => None,

        (_, EncoderBackend::Auto) => None,
    }
}

fn find_vaapi_device() -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        let default = PathBuf::from("/dev/dri/renderD128");
        if default.exists() {
            return Some(default);
        }
        let entries = std::fs::read_dir("/dev/dri").ok()?;
        let mut nodes: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("renderD"))
            })
            .collect();
        nodes.sort();
        nodes.into_iter().next()
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Detect active picture bounds using FFmpeg's `cropdetect` filter across up to 3 sample points
/// (taking the union box so dark frames do not over-crop).
pub fn detect_crop(
    tool: &Tool,
    input: &Path,
    duration: Option<Duration>,
    cancel: &CancelToken,
) -> Result<Option<CropRect>> {
    cancel.check()?;
    let sample_points: Vec<Duration> = match duration {
        Some(d) if d.as_secs() >= 30 => vec![
            Duration::from_secs_f64(d.as_secs_f64() * 0.20),
            Duration::from_secs_f64(d.as_secs_f64() * 0.50),
            Duration::from_secs_f64(d.as_secs_f64() * 0.80),
        ],
        _ => vec![Duration::ZERO],
    };

    let mut rects = Vec::new();
    for start in sample_points {
        cancel.check()?;
        let mut args = vec![
            OsString::from("-nostdin"),
            OsString::from("-hide_banner"),
        ];
        if !start.is_zero() {
            args.push(OsString::from("-ss"));
            args.push(OsString::from(format!("{:.2}", start.as_secs_f64())));
        }
        args.extend([
            OsString::from("-i"),
            input.as_os_str().to_os_string(),
            OsString::from("-t"),
            OsString::from("3"),
            OsString::from("-an"),
            OsString::from("-sn"),
            OsString::from("-vf"),
            OsString::from("cropdetect=limit=24:round=2:reset=0"),
            OsString::from("-f"),
            OsString::from("null"),
            OsString::from("-"),
        ]);

        let mut sample_rects = Vec::new();
        let _ = run_streaming(
            &tool.path,
            &args,
            cancel,
            Some(Duration::from_secs(30)),
            |_| {},
            |line| {
                if let Some(r) = parse_cropdetect_line(line) {
                    sample_rects.push(r);
                }
            },
        )?;
        if let Some(&last) = sample_rects.last() {
            rects.push(last);
        }
    }

    Ok(combine_crop_rects(&rects))
}

/// Parse a `crop=W:H:X:Y` token from a `cropdetect` stderr line.
pub fn parse_cropdetect_line(line: &str) -> Option<CropRect> {
    let idx = line.find("crop=")?;
    let token = line[idx + 5..].split_whitespace().next()?;
    let mut parts = token.split(':');
    let width = parts.next()?.parse::<u32>().ok()?;
    let height = parts.next()?.parse::<u32>().ok()?;
    let x = parts.next()?.parse::<u32>().ok()?;
    let y = parts.next()?.parse::<u32>().ok()?;
    if width < 64 || height < 64 {
        return None;
    }
    Some(CropRect { width, height, x, y })
}

fn combine_crop_rects(rects: &[CropRect]) -> Option<CropRect> {
    if rects.is_empty() {
        return None;
    }
    // Union of all sampled active rectangles (min x/y, max right/bottom), rounded to even.
    let min_x = rects.iter().map(|r| r.x).min()?;
    let min_y = rects.iter().map(|r| r.y).min()?;
    let max_r = rects.iter().map(|r| r.x.saturating_add(r.width)).max()?;
    let max_b = rects.iter().map(|r| r.y.saturating_add(r.height)).max()?;
    let x = min_x & !1;
    let y = min_y & !1;
    let width = max_r.saturating_sub(x) & !1;
    let height = max_b.saturating_sub(y) & !1;
    if width < 64 || height < 64 {
        return None;
    }
    Some(CropRect { width, height, x, y })
}

/// Build the FFMETADATA1 text for chapters and container title.
pub fn format_ffmetadata(title: Option<&str>, chapters: &[Chapter], total_duration: Option<Duration>) -> String {
    let mut out = String::from(";FFMETADATA1\n");
    if let Some(t) = title
        && !t.is_empty()
    {
        out.push_str("title=");
        out.push_str(&escape_ffmeta(t));
        out.push('\n');
    }

    for (i, ch) in chapters.iter().enumerate() {
        let start_ms = ch.start.as_millis() as u64;
        let end_ms = ch
            .end
            .or_else(|| chapters.get(i + 1).map(|next| next.start))
            .or(total_duration)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(start_ms + 1)
            .max(start_ms + 1);

        out.push_str("\n[CHAPTER]\nTIMEBASE=1/1000\n");
        out.push_str(&format!("START={start_ms}\nEND={end_ms}\n"));
        let ch_title = ch
            .title
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("Chapter {}", i + 1));
        out.push_str("title=");
        out.push_str(&escape_ffmeta(&ch_title));
        out.push('\n');
    }

    out
}

fn escape_ffmeta(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' | '=' | ';' | '#' => {
                out.push('\\');
                out.push(c);
            }
            '\n' => out.push_str("\\\n"),
            '\r' => {}
            other => out.push(other),
        }
    }
    out
}

fn build_remux_args(
    job: &MuxJob,
    container: OutputContainer,
    ffmeta_path: Option<&Path>,
    part_output: &Path,
    sink: &dyn EventSink,
) -> Vec<OsString> {
    let mut args = base_input_args(job);

    let mut next_input_idx: usize = 1;
    let mut vobsub_inputs: Vec<(usize, &VobSubInput)> = Vec::new();
    for sub in &job.vobsubs {
        if container == OutputContainer::Mp4 {
            sink.warn(&format!(
                "Dropping VobSub subtitle '{}' because MP4 does not support bitmap subtitles",
                sub.idx_path.display()
            ));
            continue;
        }
        args.push(OsString::from("-i"));
        args.push(sub.idx_path.as_os_str().to_os_string());
        vobsub_inputs.push((next_input_idx, sub));
        next_input_idx += 1;
    }

    let meta_idx = if let Some(meta) = ffmeta_path {
        args.push(OsString::from("-i"));
        args.push(meta.as_os_str().to_os_string());
        let idx = next_input_idx;
        Some(idx)
    } else {
        None
    };

    // Map selected streams and assign per-stream codecs, languages, titles, and dispositions.
    let mut out_stream_idx: u32 = 0;
    let mut out_audio_idx: u32 = 0;
    let mut out_sub_idx: u32 = 0;

    if job.streams.is_empty() {
        args.extend([OsString::from("-map"), OsString::from("0:v?")]);
        args.extend([OsString::from("-map"), OsString::from("0:a?")]);
        if container == OutputContainer::Matroska {
            args.extend([OsString::from("-map"), OsString::from("0:s?")]);
        }
        args.extend([OsString::from("-c"), OsString::from("copy")]);
    } else {
        args.extend([OsString::from("-c"), OsString::from("copy")]);
        for st in &job.streams {
            if st.kind == StreamKind::Subtitle
                && container == OutputContainer::Mp4
                && !mp4_supports_subtitle(&st.codec)
            {
                sink.warn(&format!(
                    "Dropping unsupported {} subtitle stream #{} for MP4 output",
                    if st.codec.is_empty() { "bitmap" } else { &st.codec },
                    st.index
                ));
                continue;
            }

            let map_sel = st
                .map
                .clone()
                .unwrap_or_else(|| format!("0:{}", st.index));
            args.push(OsString::from("-map"));
            args.push(OsString::from(map_sel));

            if st.kind == StreamKind::Audio {
                if is_lpcm_codec(&st.codec) {
                    apply_lpcm_codec(&mut args, out_audio_idx, st.bits, job.lpcm_mode);
                }
                out_audio_idx += 1;
            } else if st.kind == StreamKind::Subtitle {
                if container == OutputContainer::Mp4 {
                    args.push(OsString::from(format!("-c:s:{out_sub_idx}")));
                    args.push(OsString::from("mov_text"));
                }
                out_sub_idx += 1;
            }

            push_stream_meta_and_disposition(
                &mut args,
                out_stream_idx,
                &st.language,
                st.title.as_deref(),
                st.default,
                st.forced,
                st.commentary,
            );
            out_stream_idx += 1;
        }
    }

    for (in_idx, sub) in vobsub_inputs {
        args.push(OsString::from("-map"));
        args.push(OsString::from(format!("{in_idx}:s:0")));
        args.push(OsString::from(format!("-c:s:{out_sub_idx}")));
        args.push(OsString::from("copy"));
        push_stream_meta_and_disposition(
            &mut args,
            out_stream_idx,
            &sub.language,
            sub.title.as_deref(),
            sub.default,
            sub.forced,
            false,
        );
        out_sub_idx += 1;
        out_stream_idx += 1;
    }

    push_container_metadata_and_output(&mut args, job, meta_idx, container, false, part_output);
    args
}

#[allow(clippy::too_many_arguments)]
fn build_encode_args(
    job: &MuxJob,
    preset: &VideoPreset,
    selected: &SelectedEncoder,
    ten_bit: bool,
    hdr_active: bool,
    crop: Option<CropRect>,
    container: OutputContainer,
    ffmeta_path: Option<&Path>,
    part_output: &Path,
    sink: &dyn EventSink,
) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("-nostdin"),
        OsString::from("-hide_banner"),
        OsString::from("-y"),
    ];
    if selected.backend == EncoderBackend::Vaapi
        && let Some(dev) = &selected.vaapi_device
    {
        args.push(OsString::from("-vaapi_device"));
        args.push(dev.as_os_str().to_os_string());
    }
    push_input_probe_and_source(&mut args, job);

    let mut next_input_idx: usize = 1;
    let mut vobsub_inputs: Vec<(usize, &VobSubInput)> = Vec::new();
    for sub in &job.vobsubs {
        if container == OutputContainer::Mp4 {
            sink.warn(&format!(
                "Dropping VobSub subtitle '{}' because MP4 does not support bitmap subtitles",
                sub.idx_path.display()
            ));
            continue;
        }
        args.push(OsString::from("-i"));
        args.push(sub.idx_path.as_os_str().to_os_string());
        vobsub_inputs.push((next_input_idx, sub));
        next_input_idx += 1;
    }

    let meta_idx = if let Some(meta) = ffmeta_path {
        args.push(OsString::from("-i"));
        args.push(meta.as_os_str().to_os_string());
        Some(next_input_idx)
    } else {
        None
    };

    // Map streams.
    let mut out_stream_idx: u32 = 0;
    let mut out_audio_idx: u32 = 0;
    let mut out_sub_idx: u32 = 0;

    if job.streams.is_empty() {
        args.extend([OsString::from("-map"), OsString::from("0:v:0")]);
        args.extend([OsString::from("-map"), OsString::from("0:a?")]);
        if container == OutputContainer::Matroska {
            args.extend([OsString::from("-map"), OsString::from("0:s?")]);
        }
    } else {
        for st in &job.streams {
            if st.kind == StreamKind::Subtitle
                && container == OutputContainer::Mp4
                && !mp4_supports_subtitle(&st.codec)
            {
                sink.warn(&format!(
                    "Dropping unsupported {} subtitle stream #{} for MP4 output",
                    if st.codec.is_empty() { "bitmap" } else { &st.codec },
                    st.index
                ));
                continue;
            }

            let map_sel = st
                .map
                .clone()
                .unwrap_or_else(|| format!("0:{}", st.index));
            args.push(OsString::from("-map"));
            args.push(OsString::from(map_sel));

            match st.kind {
                StreamKind::Video => {}
                StreamKind::Audio => {
                    apply_audio_transcode(&mut args, out_audio_idx, st, &preset.audio, job.lpcm_mode);
                    out_audio_idx += 1;
                }
                StreamKind::Subtitle => {
                    args.push(OsString::from(format!("-c:s:{out_sub_idx}")));
                    args.push(OsString::from(if container == OutputContainer::Mp4 {
                        "mov_text"
                    } else {
                        "copy"
                    }));
                    out_sub_idx += 1;
                }
            }

            push_stream_meta_and_disposition(
                &mut args,
                out_stream_idx,
                &st.language,
                st.title.as_deref(),
                st.default,
                st.forced,
                st.commentary,
            );
            out_stream_idx += 1;
        }
    }

    for (in_idx, sub) in vobsub_inputs {
        args.push(OsString::from("-map"));
        args.push(OsString::from(format!("{in_idx}:s:0")));
        args.push(OsString::from(format!("-c:s:{out_sub_idx}")));
        args.push(OsString::from("copy"));
        push_stream_meta_and_disposition(
            &mut args,
            out_stream_idx,
            &sub.language,
            sub.title.as_deref(),
            sub.default,
            sub.forced,
            false,
        );
        out_sub_idx += 1;
        out_stream_idx += 1;
    }

    // If streams were not explicitly listed, apply global audio/subtitle codec choices.
    if job.streams.is_empty() {
        match &preset.audio {
            AudioTranscode::Copy => {
                args.extend([OsString::from("-c:a"), OsString::from("copy")]);
            }
            AudioTranscode::Aac { bitrate_kbps } => {
                args.extend([
                    OsString::from("-c:a"),
                    OsString::from("aac"),
                    OsString::from("-b:a"),
                    OsString::from(format!("{bitrate_kbps}k")),
                ]);
            }
            AudioTranscode::Opus { bitrate_kbps } => {
                args.extend([
                    OsString::from("-c:a"),
                    OsString::from("libopus"),
                    OsString::from("-b:a"),
                    OsString::from(format!("{bitrate_kbps}k")),
                ]);
            }
            AudioTranscode::Flac => {
                args.extend([OsString::from("-c:a"), OsString::from("flac")]);
            }
        }
        if container == OutputContainer::Matroska {
            args.extend([OsString::from("-c:s"), OsString::from("copy")]);
        }
    }

    // Video filter chain: bwdif (interlaced frames only) -> crop -> VAAPI upload if needed.
    let mut vf_parts: Vec<String> = Vec::new();
    if preset.deinterlace {
        vf_parts.push("bwdif=mode=send_frame:parity=auto:deint=interlaced".to_owned());
    }
    if let Some(c) = crop {
        vf_parts.push(c.as_filter());
    }
    if selected.backend == EncoderBackend::Vaapi {
        let fmt = if ten_bit { "p010" } else { "nv12" };
        vf_parts.push(format!("format={fmt},hwupload"));
    }
    if !vf_parts.is_empty() {
        args.push(OsString::from("-vf"));
        args.push(OsString::from(vf_parts.join(",")));
    }

    // Video encoder, quality, speed, pixel format, and HDR10 metadata.
    push_video_encoder_args(
        &mut args,
        selected,
        preset,
        ten_bit,
        if hdr_active { job.hdr.as_ref() } else { None },
    );

    let hevc_in_mp4 = container == OutputContainer::Mp4 && preset.codec == VideoCodec::Hevc;
    push_container_metadata_and_output(&mut args, job, meta_idx, container, hevc_in_mp4, part_output);
    args
}

fn push_video_encoder_args(
    args: &mut Vec<OsString>,
    selected: &SelectedEncoder,
    preset: &VideoPreset,
    ten_bit: bool,
    hdr: Option<&HdrMetadata>,
) {
    args.push(OsString::from("-c:v"));
    args.push(OsString::from(selected.name));

    if selected.backend != EncoderBackend::Vaapi {
        let pix_fmt = match (selected.backend, ten_bit) {
            (EncoderBackend::Software, true) => Some("yuv420p10le"),
            (EncoderBackend::Software, false) => Some("yuv420p"),
            (_, true) => Some("p010le"),
            (_, false) => None,
        };
        if let Some(fmt) = pix_fmt {
            args.push(OsString::from("-pix_fmt"));
            args.push(OsString::from(fmt));
        }
    }

    let q = preset.quality.to_string();
    match selected.name {
        "libx264" => {
            args.extend([
                OsString::from("-crf"),
                OsString::from(&q),
                OsString::from("-preset"),
                OsString::from(normalize_x26x_speed(&preset.speed)),
            ]);
        }
        "libx265" => {
            args.extend([
                OsString::from("-crf"),
                OsString::from(&q),
                OsString::from("-preset"),
                OsString::from(normalize_x26x_speed(&preset.speed)),
            ]);
            if let Some(hdr) = hdr {
                let mut params = vec![
                    "hdr-opt=1".to_owned(),
                    "repeat-headers=1".to_owned(),
                    format!(
                        "colorprim={}",
                        hdr.color_primaries.as_deref().unwrap_or("bt2020")
                    ),
                    format!(
                        "transfer={}",
                        hdr.color_trc.as_deref().unwrap_or("smpte2084")
                    ),
                    format!(
                        "colormatrix={}",
                        hdr.colorspace.as_deref().unwrap_or("bt2020nc")
                    ),
                ];
                if let Some(md) = &hdr.master_display
                    && !md.is_empty()
                {
                    params.push(format!("master-display={md}"));
                }
                if let Some(cll) = &hdr.max_cll
                    && !cll.is_empty()
                {
                    params.push(format!("max-cll={cll}"));
                }
                args.push(OsString::from("-x265-params"));
                args.push(OsString::from(params.join(":")));
            }
        }
        "libsvtav1" => {
            args.extend([
                OsString::from("-crf"),
                OsString::from(&q),
                OsString::from("-preset"),
                OsString::from(normalize_svtav1_speed(&preset.speed)),
            ]);
            if let Some(hdr) = hdr {
                let mut params = vec![
                    "enable-hdr=1".to_owned(),
                    "color-primaries=9".to_owned(),
                    "transfer-characteristics=16".to_owned(),
                    "matrix-coefficients=9".to_owned(),
                ];
                if let Some(md) = &hdr.master_display
                    && !md.is_empty()
                {
                    params.push(format!("mastering-display={md}"));
                }
                if let Some(cll) = &hdr.max_cll
                    && !cll.is_empty()
                {
                    params.push(format!("content-light={cll}"));
                }
                args.push(OsString::from("-svtav1-params"));
                args.push(OsString::from(params.join(":")));
            }
        }
        n if n.ends_with("_nvenc") => {
            args.extend([
                OsString::from("-rc"),
                OsString::from("vbr"),
                OsString::from("-cq"),
                OsString::from(&q),
                OsString::from("-b:v"),
                OsString::from("0"),
                OsString::from("-preset"),
                OsString::from(normalize_nvenc_speed(&preset.speed)),
            ]);
            if selected.codec == VideoCodec::Hevc && ten_bit {
                args.extend([OsString::from("-profile:v"), OsString::from("main10")]);
            }
        }
        n if n.ends_with("_qsv") => {
            args.extend([
                OsString::from("-global_quality"),
                OsString::from(&q),
                OsString::from("-preset"),
                OsString::from(normalize_x26x_speed(&preset.speed)),
            ]);
        }
        n if n.ends_with("_vaapi") => {
            args.extend([
                OsString::from("-rc_mode"),
                OsString::from("CQP"),
                OsString::from("-qp"),
                OsString::from(&q),
            ]);
        }
        n if n.ends_with("_amf") => {
            args.extend([
                OsString::from("-rc"),
                OsString::from("cqp"),
                OsString::from("-qp_i"),
                OsString::from(&q),
                OsString::from("-qp_p"),
                OsString::from(&q),
            ]);
        }
        n if n.ends_with("_videotoolbox") => {
            // VideoToolbox uses 1..=100 where higher is better; map CRF roughly into 45..=80.
            let vt_q = (100u8.saturating_sub(preset.quality.saturating_mul(2))).clamp(35, 85);
            args.extend([OsString::from("-q:v"), OsString::from(vt_q.to_string())]);
            if selected.codec == VideoCodec::Hevc && ten_bit {
                args.extend([OsString::from("-profile:v"), OsString::from("main10")]);
            }
        }
        _ => {}
    }

    if let Some(hdr) = hdr {
        args.extend([
            OsString::from("-color_primaries"),
            OsString::from(hdr.color_primaries.as_deref().unwrap_or("bt2020")),
            OsString::from("-color_trc"),
            OsString::from(hdr.color_trc.as_deref().unwrap_or("smpte2084")),
            OsString::from("-colorspace"),
            OsString::from(hdr.colorspace.as_deref().unwrap_or("bt2020nc")),
        ]);
    }
}

fn normalize_x26x_speed(speed: &str) -> &str {
    match speed.to_ascii_lowercase().as_str() {
        "ultrafast" => "ultrafast",
        "superfast" => "superfast",
        "veryfast" => "veryfast",
        "faster" => "faster",
        "fast" => "fast",
        "slow" => "slow",
        "slower" => "slower",
        "veryslow" => "veryslow",
        _ => "medium",
    }
}

fn normalize_svtav1_speed(speed: &str) -> String {
    if let Ok(n) = speed.trim().parse::<u8>() {
        return n.min(13).to_string();
    }
    match speed.to_ascii_lowercase().as_str() {
        "ultrafast" | "superfast" => "10",
        "veryfast" => "8",
        "faster" | "fast" => "7",
        "slow" => "5",
        "slower" => "4",
        "veryslow" => "3",
        _ => "6",
    }
    .to_owned()
}

fn normalize_nvenc_speed(speed: &str) -> &str {
    match speed.to_ascii_lowercase().as_str() {
        "ultrafast" | "superfast" => "p1",
        "veryfast" => "p2",
        "faster" => "p3",
        "fast" => "p4",
        "slow" => "p6",
        "slower" | "veryslow" => "p7",
        _ => "p5",
    }
}

fn base_input_args(job: &MuxJob) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("-nostdin"),
        OsString::from("-hide_banner"),
        OsString::from("-y"),
    ];
    push_input_probe_and_source(&mut args, job);
    args
}

fn push_input_probe_and_source(args: &mut Vec<OsString>, job: &MuxJob) {
    // Large analyze/probe windows ensure late-starting PGS/VobSub subtitles are discovered.
    args.extend([
        OsString::from("-analyzeduration"),
        OsString::from("100M"),
        OsString::from("-probesize"),
        OsString::from("100M"),
    ]);
    // Only synthesize PTS for raw MPEG-PS / MPEG-TS sources where frames may lack timestamps.
    if job.genpts || input_needs_genpts(&job.input) {
        args.extend([OsString::from("-fflags"), OsString::from("+genpts")]);
    }
    args.push(OsString::from("-i"));
    args.push(job.input.as_os_str().to_os_string());
}

fn input_needs_genpts(path: &Path) -> bool {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    matches!(ext.as_str(), "vob" | "mpg" | "mpeg" | "m2ts" | "mts" | "ts")
}

fn is_lpcm_codec(codec: &str) -> bool {
    let lower = codec.to_ascii_lowercase();
    lower.contains("lpcm") || lower == "pcm" || lower == "pcm_dvd" || lower == "pcm_bluray"
}

fn mp4_supports_subtitle(codec: &str) -> bool {
    let lower = codec.to_ascii_lowercase();
    matches!(lower.as_str(), "mov_text" | "subrip" | "srt" | "webvtt" | "tx3g")
}

fn apply_lpcm_codec(args: &mut Vec<OsString>, out_audio_idx: u32, bits: u8, mode: LpcmMode) {
    let codec = match mode {
        LpcmMode::Pcm => {
            if bits > 16 { "pcm_s24le" } else { "pcm_s16le" }
        }
        LpcmMode::Flac => "flac",
        LpcmMode::Copy => return,
    };
    args.push(OsString::from(format!("-c:a:{out_audio_idx}")));
    args.push(OsString::from(codec));
}

fn apply_audio_transcode(
    args: &mut Vec<OsString>,
    out_audio_idx: u32,
    st: &StreamSpec,
    mode: &AudioTranscode,
    lpcm_mode: LpcmMode,
) {
    match mode {
        AudioTranscode::Copy => {
            if is_lpcm_codec(&st.codec) {
                apply_lpcm_codec(args, out_audio_idx, st.bits, lpcm_mode);
            } else {
                args.push(OsString::from(format!("-c:a:{out_audio_idx}")));
                args.push(OsString::from("copy"));
            }
        }
        AudioTranscode::Aac { bitrate_kbps } => {
            args.push(OsString::from(format!("-c:a:{out_audio_idx}")));
            args.push(OsString::from("aac"));
            args.push(OsString::from(format!("-b:a:{out_audio_idx}")));
            args.push(OsString::from(format!("{bitrate_kbps}k")));
        }
        AudioTranscode::Opus { bitrate_kbps } => {
            args.push(OsString::from(format!("-c:a:{out_audio_idx}")));
            args.push(OsString::from("libopus"));
            args.push(OsString::from(format!("-b:a:{out_audio_idx}")));
            args.push(OsString::from(format!("{bitrate_kbps}k")));
            // Normalise surround layouts (e.g. 5.1(side) -> 5.1) so libopus never rejects them.
            args.push(OsString::from(format!("-filter:a:{out_audio_idx}")));
            args.push(OsString::from("aformat=channel_layouts=7.1|5.1|stereo|mono"));
        }
        AudioTranscode::Flac => {
            args.push(OsString::from(format!("-c:a:{out_audio_idx}")));
            args.push(OsString::from("flac"));
        }
    }
}

fn push_stream_meta_and_disposition(
    args: &mut Vec<OsString>,
    out_stream_idx: u32,
    language: &str,
    title: Option<&str>,
    default: bool,
    forced: bool,
    commentary: bool,
) {
    if !language.trim().is_empty() {
        let code = lang::to_639_2(language);
        args.push(OsString::from(format!("-metadata:s:{out_stream_idx}")));
        args.push(OsString::from(format!("language={code}")));
    }
    if let Some(t) = title
        && !t.is_empty()
    {
        args.push(OsString::from(format!("-metadata:s:{out_stream_idx}")));
        args.push(OsString::from(format!("title={t}")));
    }

    let mut flags = Vec::new();
    if default {
        flags.push("default");
    }
    if forced {
        flags.push("forced");
    }
    if commentary {
        flags.push("comment");
    }
    let disp = if flags.is_empty() { "0".to_owned() } else { flags.join("+") };
    // Note: in ffmpeg, `-disposition:{idx}` addresses overall output stream `idx`
    // (whereas `-disposition:s:{idx}` would address only subtitle streams).
    args.push(OsString::from(format!("-disposition:{out_stream_idx}")));
    args.push(OsString::from(disp));
}

fn push_container_metadata_and_output(
    args: &mut Vec<OsString>,
    job: &MuxJob,
    meta_idx: Option<usize>,
    container: OutputContainer,
    hevc_tag: bool,
    part_output: &Path,
) {
    if let Some(idx) = meta_idx {
        args.push(OsString::from("-map_chapters"));
        args.push(OsString::from(idx.to_string()));
        args.push(OsString::from("-map_metadata"));
        args.push(OsString::from(idx.to_string()));
    }
    if let Some(title) = &job.title
        && !title.is_empty()
    {
        args.push(OsString::from("-metadata"));
        args.push(OsString::from(format!("title={title}")));
    }
    for (k, v) in &job.tags {
        if !k.is_empty() && !v.is_empty() {
            args.push(OsString::from("-metadata"));
            args.push(OsString::from(format!("{k}={v}")));
        }
    }

    if container == OutputContainer::Mp4 {
        args.extend([OsString::from("-movflags"), OsString::from("+faststart")]);
        if hevc_tag {
            args.extend([OsString::from("-tag:v"), OsString::from("hvc1")]);
        }
    }

    args.extend([
        OsString::from("-progress"),
        OsString::from("pipe:1"),
        OsString::from("-nostats"),
        OsString::from("-f"),
        OsString::from(container.muxer_name()),
        part_output.as_os_str().to_os_string(),
    ]);
}

fn supports_attached_cover(format: &AudioFormat) -> bool {
    matches!(
        format,
        AudioFormat::Flac { .. }
            | AudioFormat::Alac
            | AudioFormat::Mp3 { .. }
            | AudioFormat::Aac { .. }
    )
}

fn build_audio_args(
    input: &Path,
    format: &AudioFormat,
    tags: &BTreeMap<String, String>,
    cover_path: Option<&Path>,
    part_output: &Path,
) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("-nostdin"),
        OsString::from("-hide_banner"),
        OsString::from("-y"),
        OsString::from("-i"),
        input.as_os_str().to_os_string(),
    ];

    if let Some(cover) = cover_path {
        args.push(OsString::from("-i"));
        args.push(cover.as_os_str().to_os_string());
        args.extend([
            OsString::from("-map"),
            OsString::from("0:a:0"),
            OsString::from("-map"),
            OsString::from("1:v:0"),
            OsString::from("-c:v"),
            OsString::from("copy"),
            OsString::from("-disposition:v:0"),
            OsString::from("attached_pic"),
        ]);
    } else {
        args.extend([OsString::from("-map"), OsString::from("0:a:0")]);
    }

    let muxer = match format {
        AudioFormat::Flac { compression } => {
            args.extend([
                OsString::from("-c:a"),
                OsString::from("flac"),
                OsString::from("-compression_level"),
                OsString::from((*compression).min(12).to_string()),
            ]);
            "flac"
        }
        AudioFormat::Alac => {
            args.extend([OsString::from("-c:a"), OsString::from("alac")]);
            "ipod"
        }
        AudioFormat::Wav => {
            args.extend([OsString::from("-c:a"), OsString::from("pcm_s16le")]);
            "wav"
        }
        AudioFormat::Mp3 { quality } => {
            args.extend([
                OsString::from("-c:a"),
                OsString::from("libmp3lame"),
                OsString::from("-q:a"),
                OsString::from((*quality).min(9).to_string()),
                OsString::from("-id3v2_version"),
                OsString::from("3"),
            ]);
            "mp3"
        }
        AudioFormat::Aac { bitrate_kbps } => {
            args.extend([
                OsString::from("-c:a"),
                OsString::from("aac"),
                OsString::from("-b:a"),
                OsString::from(format!("{bitrate_kbps}k")),
            ]);
            "ipod"
        }
        AudioFormat::Opus { bitrate_kbps } => {
            args.extend([
                OsString::from("-c:a"),
                OsString::from("libopus"),
                OsString::from("-b:a"),
                OsString::from(format!("{bitrate_kbps}k")),
            ]);
            "opus"
        }
    };

    for (k, v) in tags {
        if !k.is_empty() && !v.is_empty() {
            args.push(OsString::from("-metadata"));
            args.push(OsString::from(format!("{k}={v}")));
        }
    }

    args.extend([
        OsString::from("-progress"),
        OsString::from("pipe:1"),
        OsString::from("-nostats"),
        OsString::from("-f"),
        OsString::from(muxer),
        part_output.as_os_str().to_os_string(),
    ]);

    args
}

/// Incremental parser for FFmpeg's `-progress pipe:1` key=value blocks.
#[derive(Clone, Debug, Default)]
pub struct ProgressParser {
    out_time_us: Option<u64>,
    total_size: u64,
    last_size: u64,
    last_sample: Option<Instant>,
    last_emit: Option<Instant>,
    speed: SpeedEma,
}

impl ProgressParser {
    pub fn new() -> Self {
        Self { last_sample: Some(Instant::now()), ..Self::default() }
    }

    /// Feed one stdout line from `-progress pipe:1`. Returns `Some(Progress)` when a progress
    /// block finishes (`progress=continue` or `progress=end`), respecting the 8 Hz throttle on
    /// `continue` blocks.
    pub fn feed(&mut self, line: &str, total_duration: Option<Duration>) -> Option<Progress> {
        let (key, val) = line.trim().split_once('=')?;
        let val = val.trim();
        match key {
            "out_time_us" => {
                if let Ok(us) = val.parse::<i64>()
                    && us >= 0
                {
                    self.out_time_us = Some(us as u64);
                }
            }
            "out_time" => {
                if self.out_time_us.is_none()
                    && let Some(us) = parse_ffmpeg_time_us(val)
                {
                    self.out_time_us = Some(us);
                }
            }
            "total_size" => {
                if let Ok(bytes) = val.parse::<u64>() {
                    self.total_size = bytes;
                }
            }
            "progress" => {
                let is_end = val == "end";
                let now = Instant::now();
                let should_emit = is_end
                    || self
                        .last_emit
                        .is_none_or(|prev| now.duration_since(prev) >= Duration::from_millis(125));
                if !should_emit {
                    return None;
                }
                self.last_emit = Some(now);

                let bps = if let Some(prev) = self.last_sample {
                    let dt = now.saturating_duration_since(prev);
                    let delta = self.total_size.saturating_sub(self.last_size);
                    self.last_size = self.total_size;
                    self.last_sample = Some(now);
                    self.speed.update(delta, dt)
                } else {
                    self.last_size = self.total_size;
                    self.last_sample = Some(now);
                    0.0
                };

                let (done, total) = match total_duration {
                    Some(dur) if !dur.is_zero() => {
                        let total_ms = dur.as_millis() as u64;
                        let done_ms = if is_end {
                            total_ms
                        } else {
                            (self.out_time_us.unwrap_or(0) / 1000).min(total_ms)
                        };
                        (done_ms, total_ms)
                    }
                    _ => (self.total_size, 0),
                };

                // Reset per-block time so the next block refreshes cleanly.
                self.out_time_us = None;
                return Some(Progress { done, total, bytes_per_second: bps, lba: None });
            }
            _ => {}
        }
        None
    }
}

fn parse_ffmpeg_time_us(s: &str) -> Option<u64> {
    if s.starts_with('-') || s == "N/A" {
        return None;
    }
    let mut parts = s.split(':');
    let h: f64 = parts.next()?.parse().ok()?;
    let m: f64 = parts.next()?.parse().ok()?;
    let sec: f64 = parts.next()?.parse().ok()?;
    let total_secs = h * 3600.0 + m * 60.0 + sec;
    if total_secs < 0.0 {
        return None;
    }
    Some((total_secs * 1_000_000.0) as u64)
}

fn run_ffmpeg_job(
    tool: &Tool,
    args: &[OsString],
    part_path: &Path,
    final_path: &Path,
    duration: Option<Duration>,
    sink: &dyn EventSink,
    cancel: &CancelToken,
) -> Result<()> {
    let mut parser = ProgressParser::new();
    let run_res = run_streaming(
        &tool.path,
        args,
        cancel,
        None,
        |line| {
            if let Some(p) = parser.feed(line, duration) {
                sink.send(Event::Progress(p));
            }
        },
        |_| {},
    );

    let out = match run_res {
        Ok(o) => o,
        Err(e) => {
            let _ = std::fs::remove_file(part_path);
            return Err(e);
        }
    };

    if !out.status.success() {
        let _ = std::fs::remove_file(part_path);
        let tail = format_stderr_tail(&out.stderr_tail);
        let msg = if tail.is_empty() {
            format!("ffmpeg failed with status {}", out.status)
        } else {
            format!("ffmpeg failed ({}):\n{tail}", out.status)
        };
        return Err(Error::other(msg));
    }

    if let Err(e) = promote_part_file(part_path, final_path) {
        let _ = std::fs::remove_file(part_path);
        return Err(e);
    }

    let bytes = std::fs::metadata(final_path).map(|m| m.len()).unwrap_or(0);
    sink.send(Event::FileWritten { path: final_path.to_path_buf(), bytes });
    Ok(())
}

fn ensure_parent_dir(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    Ok(())
}

struct TempFileGuard(PathBuf);

impl TempFileGuard {
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn unique_temp_file(prefix: &str, ext: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("{prefix}-{}-{n}.{ext}", std::process::id()))
}

fn write_temp_ffmetadata(job: &MuxJob) -> Result<Option<TempFileGuard>> {
    if job.chapters.is_empty() {
        return Ok(None);
    }
    let path = unique_temp_file("mrr-chapters", "ffmetadata");
    let content = format_ffmetadata(job.title.as_deref(), &job.chapters, job.duration);
    std::fs::write(&path, content)?;
    Ok(Some(TempFileGuard(path)))
}

fn write_temp_cover(bytes: &[u8]) -> Result<TempFileGuard> {
    let ext = if bytes.starts_with(&[0x89, b'P', b'N', b'G']) { "png" } else { "jpg" };
    let path = unique_temp_file("mrr-cover", ext);
    std::fs::write(&path, bytes)?;
    Ok(TempFileGuard(path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{ToolPaths, Tools};
    use std::sync::{Arc, Mutex};

    #[test]
    fn formats_ffmetadata_with_escapes_and_chapters() {
        let chapters = vec![
            Chapter {
                start: Duration::ZERO,
                end: None,
                title: Some("Intro = Part #1; Test".to_owned()),
            },
            Chapter {
                start: Duration::from_secs(120),
                end: None,
                title: None,
            },
        ];
        let meta = format_ffmetadata(
            Some("My;Film"),
            &chapters,
            Some(Duration::from_secs(300)),
        );
        assert!(meta.starts_with(";FFMETADATA1\n"));
        assert!(meta.contains("title=My\\;Film\n"));
        assert!(meta.contains("START=0\nEND=120000\ntitle=Intro \\= Part \\#1\\; Test\n"));
        assert!(meta.contains("START=120000\nEND=300000\ntitle=Chapter 2\n"));
    }

    #[test]
    fn parses_progress_blocks_and_cropdetect() {
        let mut p = ProgressParser::new();
        let dur = Some(Duration::from_secs(10));
        assert!(p.feed("out_time_us=5000000", dur).is_none());
        assert!(p.feed("total_size=102400", dur).is_none());
        let prog = p.feed("progress=continue", dur).expect("first block emits");
        assert_eq!(prog.done, 5000);
        assert_eq!(prog.total, 10000);
        assert!((prog.fraction() - 0.5).abs() < 0.01);

        let end = p.feed("progress=end", dur).expect("end always emits");
        assert_eq!(end.done, 10000);
        assert_eq!(end.total, 10000);

        let rect = parse_cropdetect_line(
            "[Parsed_cropdetect_0 @ 0x1] x1:0 x2:719 y1:60 y2:419 w:720 h:360 x:0 y:60 pts:10 crop=720:360:0:60",
        )
        .unwrap();
        assert_eq!(rect, CropRect { width: 720, height: 360, x: 0, y: 60 });
    }

    #[test]
    fn mp4_drops_bitmap_subtitles_with_warning_and_genpts_only_for_ts_vob() {
        let warns: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let w_ref = Arc::clone(&warns);
        let sink = move |ev: Event| {
            if let Event::Log { level: mrr_core::LogLevel::Warning, message } = ev {
                w_ref.lock().unwrap().push(message);
            }
        };

        let job = MuxJob {
            input: PathBuf::from("/tmp/movie.mkv"),
            streams: vec![
                StreamSpec { index: 0, kind: StreamKind::Video, codec: "H.264".into(), ..Default::default() },
                StreamSpec { index: 1, kind: StreamKind::Audio, codec: "AC-3".into(), language: "en".into(), default: true, ..Default::default() },
                StreamSpec { index: 2, kind: StreamKind::Subtitle, codec: "PGS".into(), language: "en".into(), ..Default::default() },
            ],
            output: PathBuf::from("/tmp/out.mp4"),
            ..Default::default()
        };

        let args = build_remux_args(
            &job,
            OutputContainer::Mp4,
            None,
            Path::new("/tmp/out.mp4.part"),
            &sink,
        );
        let strs: Vec<String> = args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
        assert!(!strs.contains(&"+genpts".to_owned()), "mkv input should not set +genpts");
        assert!(strs.contains(&"+faststart".to_owned()));
        assert!(!strs.contains(&"0:2".to_owned()), "PGS subtitle should be dropped for MP4");
        assert_eq!(warns.lock().unwrap().len(), 1);

        let vob_job = MuxJob { input: PathBuf::from("/tmp/title.vob"), ..job };
        let vob_args = build_remux_args(
            &vob_job,
            OutputContainer::Matroska,
            None,
            Path::new("/tmp/out.mkv.part"),
            &NullSink,
        );
        let vob_strs: Vec<String> = vob_args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
        assert!(vob_strs.contains(&"+genpts".to_owned()), "vob input should set +genpts");
        assert!(vob_strs.contains(&"0:2".to_owned()), "MKV keeps PGS subtitle");
    }

    #[test]
    fn lpcm_remux_selects_pcm_s16le_pcm_s24le_or_flac() {
        let base_job = MuxJob {
            input: PathBuf::from("/tmp/title.m2ts"),
            streams: vec![
                StreamSpec { index: 0, kind: StreamKind::Video, codec: "H.264".into(), ..Default::default() },
                StreamSpec { index: 1, kind: StreamKind::Audio, codec: "LPCM".into(), bits: 16, language: "eng".into(), ..Default::default() },
                StreamSpec { index: 2, kind: StreamKind::Audio, codec: "LPCM".into(), bits: 24, language: "jpn".into(), ..Default::default() },
            ],
            output: PathBuf::from("/tmp/out.mkv"),
            lpcm_mode: LpcmMode::Pcm,
            ..Default::default()
        };
        let pcm_args: Vec<String> = build_remux_args(
            &base_job,
            OutputContainer::Matroska,
            None,
            Path::new("/tmp/out.mkv.part"),
            &NullSink,
        )
        .into_iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
        assert!(pcm_args.windows(2).any(|w| w == ["-c:a:0", "pcm_s16le"]));
        assert!(pcm_args.windows(2).any(|w| w == ["-c:a:1", "pcm_s24le"]));

        let flac_job = MuxJob { lpcm_mode: LpcmMode::Flac, ..base_job };
        let flac_args: Vec<String> = build_remux_args(
            &flac_job,
            OutputContainer::Matroska,
            None,
            Path::new("/tmp/out.mkv.part"),
            &NullSink,
        )
        .into_iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
        assert!(flac_args.windows(2).any(|w| w == ["-c:a:0", "flac"]));
        assert!(flac_args.windows(2).any(|w| w == ["-c:a:1", "flac"]));
    }

    #[test]
    fn real_ffmpeg_remux_encode_and_audio_when_installed() {
        let tools = Tools::detect(&ToolPaths::default());
        let Some(ffmpeg) = tools.ffmpeg else {
            return;
        };

        let dir = std::env::temp_dir().join(format!("mrr-ffmpeg-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Build a 1-second synthetic lavfi MKV with letterbox bars + audio.
        let src_mkv = dir.join("src.mkv");
        let cancel = CancelToken::new();
        let generated = run_capture(
            &ffmpeg.path,
            &[
                OsString::from("-nostdin"),
                OsString::from("-hide_banner"),
                OsString::from("-y"),
                OsString::from("-f"),
                OsString::from("lavfi"),
                OsString::from("-i"),
                OsString::from("color=c=white:s=320x200:r=24:d=1,pad=320:240:0:20:black"),
                OsString::from("-f"),
                OsString::from("lavfi"),
                OsString::from("-i"),
                OsString::from("sine=frequency=440:duration=1"),
                OsString::from("-c:v"),
                OsString::from("libx264"),
                OsString::from("-preset"),
                OsString::from("ultrafast"),
                OsString::from("-c:a"),
                OsString::from("aac"),
                src_mkv.as_os_str().to_os_string(),
            ],
            &cancel,
            Some(Duration::from_secs(15)),
        )
        .unwrap();
        assert!(generated.status.success(), "lavfi generation failed");

        // 1. Test remux with chapters + metadata + language + disposition.
        let remux_out = dir.join("remuxed.mkv");
        let remux_job = MuxJob {
            input: src_mkv.clone(),
            chapters: vec![
                Chapter { start: Duration::ZERO, end: None, title: Some("Opening".into()) },
                Chapter { start: Duration::from_millis(500), end: None, title: Some("Part 2".into()) },
            ],
            streams: vec![
                StreamSpec { index: 0, kind: StreamKind::Video, codec: "H.264".into(), default: true, ..Default::default() },
                StreamSpec { index: 1, kind: StreamKind::Audio, codec: "AAC".into(), language: "en".into(), default: true, title: Some("Main Audio".into()), ..Default::default() },
            ],
            output: remux_out.clone(),
            title: Some("Synthetic Test".into()),
            duration: Some(Duration::from_secs(1)),
            ..Default::default()
        };
        remux(&ffmpeg, &remux_job, &NullSink, &cancel).unwrap();
        assert!(remux_out.is_file());
        assert!(!part_path(&remux_out).exists());

        // 2. Test cropdetect on our letterboxed input.
        let crop = detect_crop(&ffmpeg, &src_mkv, Some(Duration::from_secs(1)), &cancel).unwrap();
        assert_eq!(crop, Some(CropRect { width: 320, height: 200, x: 0, y: 20 }));

        // 3. Test software x264 encode with deinterlace + auto_crop + Opus audio.
        let enc_out = dir.join("encoded.mkv");
        let preset = VideoPreset {
            codec: VideoCodec::H264,
            backend: EncoderBackend::Software,
            quality: 26,
            speed: "ultrafast".into(),
            deinterlace: true,
            auto_crop: true,
            audio: AudioTranscode::Opus { bitrate_kbps: 128 },
            ..Default::default()
        };
        let enc_job = MuxJob { output: enc_out.clone(), ..remux_job.clone() };
        encode(&ffmpeg, &enc_job, &preset, &NullSink, &cancel).unwrap();
        assert!(enc_out.is_file());

        // 3b. Test HEVC + HDR10 metadata preservation and verify color tags via ffprobe.
        let hevc_out = dir.join("hdr10_hevc.mkv");
        let hevc_preset = VideoPreset {
            codec: VideoCodec::Hevc,
            backend: EncoderBackend::Software,
            quality: 28,
            speed: "ultrafast".into(),
            ten_bit: true,
            preserve_hdr10: true,
            ..Default::default()
        };
        let hevc_job = MuxJob {
            output: hevc_out.clone(),
            hdr: Some(HdrMetadata::hdr10_default()),
            ..remux_job
        };
        encode(&ffmpeg, &hevc_job, &hevc_preset, &NullSink, &cancel).unwrap();
        assert!(hevc_out.is_file());
        if let Some(ffprobe) = &tools.ffprobe {
            let probe = run_capture(
                &ffprobe.path,
                &[
                    OsString::from("-v"),
                    OsString::from("error"),
                    OsString::from("-select_streams"),
                    OsString::from("v:0"),
                    OsString::from("-show_entries"),
                    OsString::from("stream=pix_fmt,color_primaries,color_transfer,color_space"),
                    OsString::from("-of"),
                    OsString::from("default=noprint_wrappers=1"),
                    hevc_out.as_os_str().to_os_string(),
                ],
                &cancel,
                Some(Duration::from_secs(10)),
            )
            .unwrap();
            let joined = probe.stdout.join("\n");
            assert!(joined.contains("pix_fmt=yuv420p10le"), "got:\n{joined}");
            assert!(joined.contains("color_primaries=bt2020"), "got:\n{joined}");
            assert!(joined.contains("color_transfer=smpte2084"), "got:\n{joined}");
            assert!(joined.contains("color_space=bt2020nc"), "got:\n{joined}");
        }

        // 4. Test audio encoding (FLAC + tags + cover, WAV, MP3, Opus).
        let src_wav = dir.join("tone.wav");
        let cover_jpg = dir.join("cover.jpg");
        let _ = run_capture(
            &ffmpeg.path,
            &[
                OsString::from("-nostdin"),
                OsString::from("-y"),
                OsString::from("-f"),
                OsString::from("lavfi"),
                OsString::from("-i"),
                OsString::from("sine=frequency=440:duration=0.5"),
                src_wav.as_os_str().to_os_string(),
            ],
            &cancel,
            Some(Duration::from_secs(10)),
        )
        .unwrap();
        let _ = run_capture(
            &ffmpeg.path,
            &[
                OsString::from("-nostdin"),
                OsString::from("-y"),
                OsString::from("-f"),
                OsString::from("lavfi"),
                OsString::from("-i"),
                OsString::from("color=c=red:s=64x64:d=1"),
                OsString::from("-frames:v"),
                OsString::from("1"),
                cover_jpg.as_os_str().to_os_string(),
            ],
            &cancel,
            Some(Duration::from_secs(10)),
        )
        .unwrap();
        let cover_bytes = std::fs::read(&cover_jpg).unwrap();
        let mut tags = BTreeMap::new();
        tags.insert("title".into(), "Tone".into());
        tags.insert("artist".into(), "Tester".into());

        for (name, fmt) in [
            ("out.flac", AudioFormat::Flac { compression: 5 }),
            ("out.m4a", AudioFormat::Alac),
            ("out.wav", AudioFormat::Wav),
            ("out.mp3", AudioFormat::Mp3 { quality: 2 }),
            ("out_aac.m4a", AudioFormat::Aac { bitrate_kbps: 192 }),
            ("out.opus", AudioFormat::Opus { bitrate_kbps: 128 }),
        ] {
            let out_p = dir.join(name);
            encode_audio(&ffmpeg, &src_wav, &fmt, &tags, Some(&cover_bytes), &out_p).unwrap();
            assert!(out_p.is_file(), "{name} should be written");
            assert!(!part_path(&out_p).exists(), "{name}.part should be promoted");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
