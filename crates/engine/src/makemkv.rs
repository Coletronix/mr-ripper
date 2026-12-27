//! MakeMKV (`makemkvcon`) robot-mode parser and disc scan / rip / backup integration.
//!
//! MakeMKV is a separate program installed and licensed by the user. This module only invokes a
//! user-installed `makemkvcon` executable and parses its documented `-r` (robot mode) output.

use crate::naming::unique_path;
use crate::titles::{clean_label, rank};
use crate::tools::{Tool, format_stderr_tail, run_capture, run_streaming};
use mrr_core::lang;
use mrr_core::{
    CancelToken, Disc, DiscKind, Error, Event, EventSink, LogLevel, Need, Progress, Protection, Result,
    Source, Stream, StreamKind, Title,
};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// `AP_ItemAttributeId` constants from MakeMKV's `apdefs.h`.
pub mod attr {
    pub const TYPE: u32 = 1;
    pub const NAME: u32 = 2;
    pub const LANG_CODE: u32 = 3;
    pub const LANG_NAME: u32 = 4;
    pub const CODEC_ID: u32 = 5;
    pub const CODEC_SHORT: u32 = 6;
    pub const CODEC_LONG: u32 = 7;
    pub const CHAPTER_COUNT: u32 = 8;
    pub const DURATION: u32 = 9;
    pub const DISK_SIZE: u32 = 10;
    pub const DISK_SIZE_BYTES: u32 = 11;
    pub const STREAM_TYPE_EXTENSION: u32 = 12;
    pub const BITRATE: u32 = 13;
    pub const AUDIO_CHANNELS_COUNT: u32 = 14;
    pub const ANGLE_INFO: u32 = 15;
    pub const SOURCE_FILE_NAME: u32 = 16;
    pub const AUDIO_SAMPLE_RATE: u32 = 17;
    pub const AUDIO_SAMPLE_SIZE: u32 = 18;
    pub const VIDEO_SIZE: u32 = 19;
    pub const VIDEO_ASPECT_RATIO: u32 = 20;
    pub const VIDEO_FRAME_RATE: u32 = 21;
    pub const STREAM_FLAGS: u32 = 22;
    pub const DATE_TIME: u32 = 23;
    pub const ORIGINAL_TITLE_ID: u32 = 24;
    pub const SEGMENTS_COUNT: u32 = 25;
    pub const SEGMENTS_MAP: u32 = 26;
    pub const OUTPUT_FILE_NAME: u32 = 27;
    pub const METADATA_LANG_CODE: u32 = 28;
    pub const METADATA_LANG_NAME: u32 = 29;
    pub const TREE_INFO: u32 = 30;
    pub const PANEL_TITLE: u32 = 31;
    pub const VOLUME_NAME: u32 = 32;
    pub const ORDER_WEIGHT: u32 = 33;
    pub const MKV_FLAGS: u32 = 38;
    pub const MKV_FLAGS_TEXT: u32 = 39;
    pub const AUDIO_CHANNEL_LAYOUT_NAME: u32 = 40;
    pub const COMMENT: u32 = 49;
    pub const OFFSET_SEQUENCE_ID: u32 = 50;
}

/// "This disc requires Java runtime (JRE), but none was found."
const MSG_NO_JAVA: u32 = 3345;

/// Bitmask flags in `ap_iaStreamFlags` (attribute 22).
pub mod stream_flags {
    pub const DIRECTORS_COMMENTS: u32 = 1;
    pub const ALTERNATE_DIRECTORS_COMMENTS: u32 = 2;
    pub const FOR_VISUALLY_IMPAIRED: u32 = 4;
    pub const CORE_AUDIO: u32 = 256;
    pub const SECONDARY_AUDIO: u32 = 512;
    pub const HAS_CORE_AUDIO: u32 = 1024;
    pub const DERIVED_STREAM: u32 = 2048;
    pub const FORCED_SUBTITLES: u32 = 4096;
}

/// A parsed line from `makemkvcon -r --progress=-same`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RobotLine {
    Msg {
        code: u32,
        flags: u32,
        count: u32,
        message: String,
        format: String,
        params: Vec<String>,
    },
    Prgt {
        code: u32,
        id: u32,
        name: String,
    },
    Prgc {
        code: u32,
        id: u32,
        name: String,
    },
    Prgv {
        current: u32,
        total: u32,
        max: u32,
    },
    Drv {
        index: u32,
        visible: u32,
        enabled: u32,
        flags: u32,
        drive_name: String,
        disc_name: String,
        device: String,
    },
    Tcout {
        count: u32,
    },
    Cinfo {
        attr_id: u32,
        code: u32,
        value: String,
    },
    Tinfo {
        title_id: u32,
        attr_id: u32,
        code: u32,
        value: String,
    },
    Sinfo {
        title_id: u32,
        stream_id: u32,
        attr_id: u32,
        code: u32,
        value: String,
    },
    Unknown(String),
}

/// Format a [`Source`] into the MakeMKV source specifier (`dev:...`, `iso:...`, `file:...`).
pub fn source_spec(source: &Source) -> String {
    match source {
        Source::Drive(dev) => {
            if dev.starts_with("dev:") || dev.starts_with("disc:") {
                dev.clone()
            } else {
                format!("dev:{dev}")
            }
        }
        Source::Iso(path) => format!("iso:{}", path.display()),
        Source::Folder(path) => format!("file:{}", path.display()),
    }
}

/// Parse one line of `makemkvcon -r` output. Unknown or unrecognised lines yield
/// [`RobotLine::Unknown`] instead of failing.
pub fn parse_line(line: &str) -> RobotLine {
    let trimmed = line.trim();
    let Some((tag, rest)) = trimmed.split_once(':') else {
        return RobotLine::Unknown(trimmed.to_owned());
    };
    let fields = parse_csv_fields(rest);

    match tag {
        "MSG" => {
            let (Some(code), Some(flags), Some(count)) = (
                parse_u32(&fields, 0),
                parse_u32(&fields, 1),
                parse_u32(&fields, 2),
            ) else {
                return RobotLine::Unknown(trimmed.to_owned());
            };
            let message = fields.get(3).cloned().unwrap_or_default();
            let format = fields.get(4).cloned().unwrap_or_default();
            let params = if fields.len() > 5 { fields[5..].to_vec() } else { Vec::new() };
            RobotLine::Msg { code, flags, count, message, format, params }
        }
        "PRGT" => {
            let (Some(code), Some(id)) = (parse_u32(&fields, 0), parse_u32(&fields, 1)) else {
                return RobotLine::Unknown(trimmed.to_owned());
            };
            let name = fields.get(2).cloned().unwrap_or_default();
            RobotLine::Prgt { code, id, name }
        }
        "PRGC" => {
            let (Some(code), Some(id)) = (parse_u32(&fields, 0), parse_u32(&fields, 1)) else {
                return RobotLine::Unknown(trimmed.to_owned());
            };
            let name = fields.get(2).cloned().unwrap_or_default();
            RobotLine::Prgc { code, id, name }
        }
        "PRGV" => {
            let (Some(current), Some(total), Some(max)) = (
                parse_u32(&fields, 0),
                parse_u32(&fields, 1),
                parse_u32(&fields, 2),
            ) else {
                return RobotLine::Unknown(trimmed.to_owned());
            };
            RobotLine::Prgv { current, total, max }
        }
        "DRV" => {
            let (Some(index), Some(visible), Some(enabled), Some(flags)) = (
                parse_u32(&fields, 0),
                parse_u32(&fields, 1),
                parse_u32(&fields, 2),
                parse_u32(&fields, 3),
            ) else {
                return RobotLine::Unknown(trimmed.to_owned());
            };
            RobotLine::Drv {
                index,
                visible,
                enabled,
                flags,
                drive_name: fields.get(4).cloned().unwrap_or_default(),
                disc_name: fields.get(5).cloned().unwrap_or_default(),
                device: fields.get(6).cloned().unwrap_or_default(),
            }
        }
        "TCOUT" => match parse_u32(&fields, 0) {
            Some(count) => RobotLine::Tcout { count },
            None => RobotLine::Unknown(trimmed.to_owned()),
        },
        "CINFO" => {
            let (Some(attr_id), Some(code)) = (parse_u32(&fields, 0), parse_u32(&fields, 1)) else {
                return RobotLine::Unknown(trimmed.to_owned());
            };
            let value = fields.get(2).cloned().unwrap_or_default();
            RobotLine::Cinfo { attr_id, code, value }
        }
        "TINFO" => {
            let (Some(title_id), Some(attr_id), Some(code)) = (
                parse_u32(&fields, 0),
                parse_u32(&fields, 1),
                parse_u32(&fields, 2),
            ) else {
                return RobotLine::Unknown(trimmed.to_owned());
            };
            let value = fields.get(3).cloned().unwrap_or_default();
            RobotLine::Tinfo { title_id, attr_id, code, value }
        }
        "SINFO" => {
            let (Some(title_id), Some(stream_id), Some(attr_id), Some(code)) = (
                parse_u32(&fields, 0),
                parse_u32(&fields, 1),
                parse_u32(&fields, 2),
                parse_u32(&fields, 3),
            ) else {
                return RobotLine::Unknown(trimmed.to_owned());
            };
            let value = fields.get(4).cloned().unwrap_or_default();
            RobotLine::Sinfo { title_id, stream_id, attr_id, code, value }
        }
        _ => RobotLine::Unknown(trimmed.to_owned()),
    }
}

fn parse_u32(fields: &[String], index: usize) -> Option<u32> {
    fields.get(index)?.trim().parse::<u32>().ok()
}

/// Parse MakeMKV's comma-separated quoted CSV fields, handling `\"`, `\\`, `\n`, `\r`, `\t`, and
/// `""` escapes.
pub fn parse_csv_fields(input: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut chars = input.chars().peekable();

    loop {
        while chars.peek().is_some_and(|c| *c == ' ' || *c == '\t') {
            chars.next();
        }
        if chars.peek().is_none() {
            break;
        }

        let mut field = String::new();
        if chars.peek() == Some(&'"') {
            chars.next(); // opening quote
            while let Some(c) = chars.next() {
                match c {
                    '\\' => match chars.next() {
                        Some('"') => field.push('"'),
                        Some('\\') => field.push('\\'),
                        Some('n') => field.push('\n'),
                        Some('r') => field.push('\r'),
                        Some('t') => field.push('\t'),
                        Some(other) => {
                            field.push('\\');
                            field.push(other);
                        }
                        None => field.push('\\'),
                    },
                    '"' => {
                        if chars.peek() == Some(&'"') {
                            chars.next();
                            field.push('"');
                        } else {
                            break;
                        }
                    }
                    other => field.push(other),
                }
            }
            // Skip any trailing whitespace before the comma.
            while chars.peek().is_some_and(|c| *c != ',') {
                chars.next();
            }
        } else {
            while let Some(&c) = chars.peek() {
                if c == ',' {
                    break;
                }
                field.push(c);
                chars.next();
            }
            field = field.trim().to_owned();
        }

        fields.push(field);

        if chars.peek() == Some(&',') {
            chars.next();
            if chars.peek().is_none() {
                fields.push(String::new());
                break;
            }
        } else {
            break;
        }
    }

    fields
}

/// Scan a disc, ISO image, or folder using `makemkvcon -r --progress=-same --noscan`.
pub fn scan(
    tool: &Tool,
    source: &Source,
    min_length_secs: u32,
    sink: &dyn EventSink,
    cancel: &CancelToken,
) -> Result<Disc> {
    let args = vec![
        OsString::from("-r"),
        OsString::from("--progress=-same"),
        OsString::from("--noscan"),
        OsString::from(format!("--minlength={min_length_secs}")),
        OsString::from("info"),
        OsString::from(source_spec(source)),
    ];

    let mut parsed_lines = Vec::new();
    let mut messages = Vec::new();
    let mut progress_throttle = ProgressThrottle::new();

    let out = run_streaming(
        &tool.path,
        &tool.args(&args),
        cancel,
        None,
        |line| {
            let item = parse_line(line);
            forward_robot_event(&item, sink, &mut progress_throttle, &mut messages);
            parsed_lines.push(item);
        },
        |_| {},
    )?;

    if let Some(err) = classify_failure(&messages, out.status.success(), &out.stderr_tail) {
        return Err(err);
    }

    let disc = build_disc_from_lines(&parsed_lines);
    if disc.titles.is_empty()
        && let Some(err) = classify_empty_scan(&messages)
    {
        return Err(err);
    }
    Ok(disc)
}

/// Rip a single title by its MakeMKV title ID into `out_dir`, staging in a `.part` directory so
/// partial output is removed on cancel or error and the final `.mkv` is moved atomically.
pub fn rip_title(
    tool: &Tool,
    source: &Source,
    title_id: u32,
    out_dir: &Path,
    sink: &dyn EventSink,
    cancel: &CancelToken,
) -> Result<PathBuf> {
    rip_title_with_min_length(tool, source, title_id, None, None, out_dir, sink, cancel)
}

/// Like [`rip_title`], with an optional `--minlength` matching the value passed to [`scan`] so
/// MakeMKV assigns identical title IDs.
#[allow(clippy::too_many_arguments)]
pub fn rip_title_with_min_length(
    tool: &Tool,
    source: &Source,
    title_id: u32,
    min_length_secs: Option<u32>,
    profile: Option<&Path>,
    out_dir: &Path,
    sink: &dyn EventSink,
    cancel: &CancelToken,
) -> Result<PathBuf> {
    std::fs::create_dir_all(out_dir)?;
    let staging = unique_staging_dir(out_dir, &format!(".mrr-title-{title_id}"));
    std::fs::create_dir_all(&staging)?;

    let mut args = vec![
        OsString::from("-r"),
        OsString::from("--progress=-same"),
        OsString::from("--noscan"),
    ];
    if let Some(min_len) = min_length_secs {
        args.push(OsString::from(format!("--minlength={min_len}")));
    }
    if let Some(profile) = profile {
        let mut arg = OsString::from("--profile=");
        arg.push(profile);
        args.push(arg);
    }
    args.push(OsString::from("mkv"));
    args.push(OsString::from(source_spec(source)));
    args.push(OsString::from(title_id.to_string()));
    args.push(staging.as_os_str().to_os_string());

    let mut messages = Vec::new();
    let mut progress_throttle = ProgressThrottle::new();

    let run_res = run_streaming(
        &tool.path,
        &tool.args(&args),
        cancel,
        None,
        |line| {
            let item = parse_line(line);
            forward_robot_event(&item, sink, &mut progress_throttle, &mut messages);
        },
        |_| {},
    );

    let out = match run_res {
        Ok(o) => o,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e);
        }
    };

    if let Some(err) = classify_failure(&messages, out.status.success(), &out.stderr_tail) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(err);
    }

    let produced = find_single_mkv(&staging);
    let Some(src_mkv) = produced else {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(Error::other(format!(
            "MakeMKV completed without writing an MKV file for title {title_id}"
        )));
    };

    let file_name = src_mkv
        .file_name()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("title_{title_id:02}.mkv")));
    let final_path = unique_path(&out_dir.join(file_name));

    if let Err(e) = std::fs::rename(&src_mkv, &final_path) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(Error::Io(e));
    }
    let _ = std::fs::remove_dir_all(&staging);

    let bytes = std::fs::metadata(&final_path).map(|m| m.len()).unwrap_or(0);
    sink.send(Event::FileWritten { path: final_path.clone(), bytes });
    Ok(final_path)
}

/// Copies the whole disc in a drive, decrypted, to `target`, which must not exist. MakeMKV makes an image file of a DVD,
/// if the name ends in ".iso", and a folder of a Blu-ray. The caller removes what a failure leaves behind.
pub fn backup(tool: &Tool, source: &Source, target: &Path, sink: &dyn EventSink, cancel: &CancelToken) -> Result<()> {
    let Source::Drive(device) = source else {
        return Err(Error::other("only a disc in a drive can be copied this way; titles of an image can still be ripped"));
    };
    let disc = disc_number(tool, device, cancel)?;
    let mut args: Vec<OsString> = ["-r", "--progress=-same", "--decrypt", "backup"].map(OsString::from).to_vec();
    args.push(disc.into());
    args.push(target.into());
    let mut messages = Vec::new();
    let mut throttle = ProgressThrottle::new();
    let output = run_streaming(
        &tool.path,
        &tool.args(&args),
        cancel,
        None,
        |line| forward_robot_event(&parse_line(line), sink, &mut throttle, &mut messages),
        |_| {},
    )?;
    if let Some(error) = classify_failure(&messages, output.status.success(), &output.stderr_tail) {
        return Err(error);
    }
    if !target.exists() {
        return Err(Error::other("MakeMKV did not write a copy"));
    }
    Ok(())
}

/// Copying a disc takes MakeMKV's own number for the drive ("disc:1"), which need not follow the system's order.
fn disc_number(tool: &Tool, device: &str, cancel: &CancelToken) -> Result<String> {
    // There is no such disc: this only makes it list the drives.
    let args = ["-r", "--cache=1", "info", "disc:9999"];
    let output = run_capture(&tool.path, &tool.args(&args), cancel, Some(Duration::from_secs(120)))?;
    find_disc_number(&output.stdout, device)
        .map(|index| format!("disc:{index}"))
        .ok_or_else(|| Error::other(format!("MakeMKV does not see the drive {device}")))
}

fn find_disc_number(lines: &[String], wanted: &str) -> Option<u32> {
    // Windows has two ways to write a drive: with a device prefix and as a bare letter.
    let plain = |name: &str| name.trim_start_matches(['\\', '.', '/']).trim_end_matches(['\\', ':']).to_lowercase();
    lines.iter().find_map(|line| match parse_line(line) {
        RobotLine::Drv { index, device, .. } if !device.is_empty() && plain(&device) == plain(wanted) => Some(index),
        _ => None,
    })
}

fn unique_staging_dir(parent: &Path, prefix: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    parent.join(format!("{prefix}-{}-{n}.part", std::process::id()))
}

fn find_single_mkv(dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut mkvs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("mkv"))
        })
        .collect();
    mkvs.sort();
    mkvs.into_iter().next()
}

struct ProgressThrottle {
    last_emit: Option<Instant>,
}

impl ProgressThrottle {
    fn new() -> Self {
        Self { last_emit: None }
    }

    fn maybe_emit(&mut self, sink: &dyn EventSink, done: u64, total: u64, force: bool) {
        let now = Instant::now();
        let should = force
            || self
                .last_emit
                .is_none_or(|prev| now.duration_since(prev) >= Duration::from_millis(125));
        if should {
            self.last_emit = Some(now);
            sink.send(Event::Progress(Progress {
                done,
                total,
                bytes_per_second: 0.0,
                lba: None,
            }));
        }
    }
}

fn forward_robot_event(
    line: &RobotLine,
    sink: &dyn EventSink,
    throttle: &mut ProgressThrottle,
    messages: &mut Vec<(u32, u32, String)>,
) {
    match line {
        RobotLine::Prgt { name, .. } | RobotLine::Prgc { name, .. } => {
            if !name.is_empty() {
                sink.send(Event::Step { name: name.clone() });
            }
        }
        RobotLine::Prgv { current, total, max } => {
            if *max > 0 {
                // Use overall progress (`total`) when non-zero, else sub-task (`current`).
                let done = if *total > 0 { *total } else { *current };
                let force = done == 0 || done >= *max;
                throttle.maybe_emit(sink, u64::from(done), u64::from(*max), force);
            }
        }
        RobotLine::Msg { code, flags, message, .. } => {
            messages.push((*code, *flags, message.clone()));
            if !message.is_empty() {
                // The kinds of message box in MakeMKV's own window; a plain "done" box is 260.
                let level = match flags & 0x0F0E {
                    0x0204 => LogLevel::Error,
                    0x0404 => LogLevel::Warning,
                    _ => LogLevel::Info,
                };
                sink.send(Event::Log { level, message: message.clone() });
            }
        }
        _ => {}
    }
}

/// What the user has to sort out when MakeMKV itself is the problem, not the disc.
fn blocked(need: Need, message: &str) -> Error {
    Error::Blocked { need, message: message.to_owned() }
}

/// Licence messages that also come up when everything works, because DVDs need no licence. They only
/// explain a failure that happened anyway.
fn licence_reason(messages: &[(u32, u32, String)]) -> Option<Error> {
    messages.iter().find_map(|(_, _, message)| {
        let lower = message.to_ascii_lowercase();
        if lower.contains("temporary key has expired") {
            return Some(blocked(Need::KeyExpired, "The MakeMKV key on this computer has run out"));
        }
        (lower.contains("evaluation") && lower.contains("expired")).then(|| blocked(Need::TrialOver, "MakeMKV's trial is over"))
    })
}

/// Turns what MakeMKV said into something the user can act on. It sometimes exits with 0 after failing, so its
/// messages count for more than its exit code.
pub fn classify_failure(
    messages: &[(u32, u32, String)],
    exit_success: bool,
    stderr_tail: &[String],
) -> Option<Error> {
    for (code, _flags, msg) in messages {
        let lower = msg.to_ascii_lowercase();

        if *code == 5021 || lower.contains("this application version is too old") {
            return Some(blocked(Need::MakeMkvTooOld, "This version of MakeMKV is too old and has stopped working"));
        }
        if lower.contains("evaluation period not started") || lower.contains("start makemkv evaluation from a third-party") {
            return Some(blocked(Need::TrialNotStarted, "MakeMKV's trial has not been started"));
        }
        if lower.contains("evaluation period has expired") {
            return Some(blocked(Need::TrialOver, "MakeMKV's trial is over"));
        }
        if lower.contains("libredrive compatible drive is required") {
            return Some(blocked(Need::Drive4k, "This drive does not hand out the data of 4K discs"));
        }
        if lower.contains("blocked access to optical drive") {
            return Some(blocked(Need::DriveAccess, "The system does not let MakeMKV use the drive"));
        }

        if lower.contains("no disc inserted")
            || lower.contains("medium not present")
            || lower.contains("can't locate drive")
        {
            return Some(Error::NoDisc);
        }

        if lower.contains("volume key is unknown")
            || lower.contains("can't be decrypted")
            || lower.contains("cannot be decrypted")
            || (lower.contains("aacs") && lower.contains("fail"))
            || (lower.contains("bd+") && lower.contains("fail"))
        {
            return Some(Error::Protected {
                what: "Blu-ray disc".to_owned(),
                hint: format!(
                    "MakeMKV could not decrypt this disc yet ({msg}). Make sure MakeMKV is up to date."
                ),
            });
        }
    }

    if exit_success {
        return None;
    }
    if let Some(reason) = licence_reason(messages) {
        return Some(reason);
    }

    // Fallback error with the last MakeMKV message and stderr tail.
    let last_msg = messages
        .iter()
        .rev()
        .find(|(_, _, m)| !m.trim().is_empty())
        .map(|(_, _, m)| m.as_str());
    let stderr_summary = format_stderr_tail(stderr_tail);

    let detail = match (last_msg, stderr_summary.is_empty()) {
        (Some(m), true) => format!("makemkvcon failed: {m}"),
        (Some(m), false) => format!("makemkvcon failed: {m}\n{stderr_summary}"),
        (None, false) => format!("makemkvcon failed:\n{stderr_summary}"),
        (None, true) => "makemkvcon exited with an error".to_owned(),
    };
    Some(Error::other(detail))
}

fn classify_empty_scan(messages: &[(u32, u32, String)]) -> Option<Error> {
    if let Some(reason) = licence_reason(messages) {
        return Some(reason);
    }
    for (_, _, msg) in messages {
        let lower = msg.to_ascii_lowercase();
        if lower.contains("failed to open disc") || lower.contains("error occurred while reading") {
            return Some(Error::other(format!("MakeMKV could not read disc: {msg}")));
        }
    }
    None
}

/// Build a [`Disc`] model from parsed MakeMKV robot-mode lines and rank its titles.
pub fn build_disc_from_lines(lines: &[RobotLine]) -> Disc {
    let mut cinfo: BTreeMap<u32, String> = BTreeMap::new();
    let mut tinfo: BTreeMap<u32, BTreeMap<u32, String>> = BTreeMap::new();
    let mut sinfo: BTreeMap<u32, BTreeMap<u32, BTreeMap<u32, String>>> = BTreeMap::new();
    let mut schemes: Vec<String> = Vec::new();
    let mut needs = Vec::new();

    for line in lines {
        match line {
            RobotLine::Cinfo { attr_id, value, .. } => {
                cinfo.insert(*attr_id, value.clone());
            }
            RobotLine::Tinfo { title_id, attr_id, value, .. } => {
                tinfo
                    .entry(*title_id)
                    .or_default()
                    .insert(*attr_id, value.clone());
            }
            RobotLine::Sinfo { title_id, stream_id, attr_id, value, .. } => {
                sinfo
                    .entry(*title_id)
                    .or_default()
                    .entry(*stream_id)
                    .or_default()
                    .insert(*attr_id, value.clone());
            }
            RobotLine::Msg { code, message, .. } => {
                if *code == MSG_NO_JAVA && needs.is_empty() {
                    needs.push(Need::Java);
                }
                let upper = message.to_ascii_uppercase();
                for (needle, label) in [
                    ("AACS V", "AACS"),
                    ("AACS", "AACS"),
                    ("BD+", "BD+"),
                    ("CSS", "CSS"),
                ] {
                    if upper.contains(needle) && !schemes.iter().any(|s| s == label) {
                        schemes.push(label.to_owned());
                    }
                }
            }
            _ => {}
        }
    }

    let mut kind = detect_disc_kind(cinfo.get(&attr::TYPE).map(String::as_str).unwrap_or(""));
    let label = cinfo
        .get(&attr::VOLUME_NAME)
        .or_else(|| cinfo.get(&attr::NAME))
        .cloned()
        .unwrap_or_default();
    let raw_name = cinfo.get(&attr::NAME).cloned().unwrap_or_default();
    let name = if !raw_name.is_empty() && raw_name != label && raw_name.chars().any(char::is_lowercase) {
        raw_name
    } else if !label.is_empty() {
        clean_label(&label)
    } else {
        clean_label(&raw_name)
    };

    let mut titles = Vec::with_capacity(tinfo.len());
    for (&title_id, tattrs) in &tinfo {
        let duration = tattrs
            .get(&attr::DURATION)
            .and_then(|s| parse_hms(s))
            .unwrap_or_default();
        let bytes = tattrs
            .get(&attr::DISK_SIZE_BYTES)
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let chapter_count = tattrs
            .get(&attr::CHAPTER_COUNT)
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0);
        let chapters = synthesize_chapters(chapter_count, duration);

        let origin = match (
            tattrs.get(&attr::SOURCE_FILE_NAME),
            tattrs.get(&attr::COMMENT),
        ) {
            (Some(src), Some(comment)) if !comment.is_empty() => format!("{src} ({comment})"),
            (Some(src), _) => src.clone(),
            (None, Some(comment)) => comment.clone(),
            (None, None) => String::new(),
        };

        let title_name = tattrs
            .get(&attr::NAME)
            .filter(|s| !s.is_empty())
            .cloned()
            .unwrap_or_else(|| format!("Title {}", title_id + 1));

        let segments = tattrs.get(&attr::SEGMENTS_MAP).cloned().unwrap_or_default();
        let (angle, angles) = tattrs
            .get(&attr::ANGLE_INFO)
            .map(|s| parse_angle_info(s))
            .unwrap_or((1, 1));

        let mut streams = Vec::new();
        if let Some(title_streams) = sinfo.get(&title_id) {
            for (&stream_id, sattrs) in title_streams {
                let stream = build_stream(stream_id, sattrs);
                if stream.kind == StreamKind::Video
                    && (stream.width >= 3840 || stream.height >= 2160)
                    && matches!(kind, DiscKind::BluRay | DiscKind::Unknown)
                {
                    kind = DiscKind::UltraHd;
                }
                streams.push(stream);
            }
        }

        titles.push(Title {
            id: title_id,
            name: title_name,
            origin,
            duration,
            bytes,
            chapters,
            streams,
            segments,
            angle,
            angles,
            main: false,
            reason: String::new(),
            duplicate_of: None,
            regions: Vec::new(),
        });
    }

    rank(&mut titles);

    let total_bytes = titles.iter().map(|t| t.bytes).max().unwrap_or(0);

    Disc {
        kind,
        label,
        name,
        bytes: total_bytes,
        sectors: total_bytes / mrr_core::SECTOR as u64,
        protection: Protection { schemes, readable: true, hint: None, needs },
        titles,
        tracks: Vec::new(),
        game: None,
        engine: "makemkv".to_owned(),
    }
}

fn detect_disc_kind(type_str: &str) -> DiscKind {
    let lower = type_str.to_ascii_lowercase();
    if lower.contains("uhd") || lower.contains("ultra hd") {
        DiscKind::UltraHd
    } else if lower.contains("blu-ray") || lower.contains("bluray") || lower.contains("bdmv") {
        DiscKind::BluRay
    } else if lower.contains("dvd") {
        DiscKind::Dvd
    } else {
        DiscKind::Unknown
    }
}

fn build_stream(index: u32, attrs: &BTreeMap<u32, String>) -> Stream {
    let type_str = attrs.get(&attr::TYPE).map(String::as_str).unwrap_or("");
    let kind = match type_str.to_ascii_lowercase().as_str() {
        s if s.contains("video") => StreamKind::Video,
        s if s.contains("audio") => StreamKind::Audio,
        s if s.contains("sub") => StreamKind::Subtitle,
        _ => StreamKind::Video,
    };

    let codec_id = attrs.get(&attr::CODEC_ID).map(String::as_str).unwrap_or("");
    let codec_short = attrs.get(&attr::CODEC_SHORT).map(String::as_str).unwrap_or("");
    let codec_long = attrs.get(&attr::CODEC_LONG).map(String::as_str).unwrap_or("");
    let name = attrs.get(&attr::NAME).map(String::as_str).unwrap_or("");
    let tree = attrs.get(&attr::TREE_INFO).map(String::as_str).unwrap_or("");

    let codec = normalize_codec(codec_id, codec_short, codec_long, name, tree);
    let raw_lang = attrs.get(&attr::LANG_CODE).map(String::as_str).unwrap_or("");
    let language = if raw_lang.is_empty() { String::new() } else { lang::to_639_2(raw_lang) };

    let (width, height) = attrs
        .get(&attr::VIDEO_SIZE)
        .and_then(|s| parse_dimensions(s))
        .unwrap_or((0, 0));
    let frame_rate = attrs
        .get(&attr::VIDEO_FRAME_RATE)
        .and_then(|s| parse_frame_rate(s))
        .unwrap_or(0.0);
    let aspect = attrs
        .get(&attr::VIDEO_ASPECT_RATIO)
        .cloned()
        .unwrap_or_default();

    let hdr = detect_hdr(codec_long, name, tree);

    let channels = attrs
        .get(&attr::AUDIO_CHANNELS_COUNT)
        .and_then(|s| s.parse::<u8>().ok())
        .unwrap_or(0);
    let layout = attrs
        .get(&attr::AUDIO_CHANNEL_LAYOUT_NAME)
        .map(|s| normalize_layout(s, channels))
        .unwrap_or_else(|| default_layout(channels));
    let sample_rate = attrs
        .get(&attr::AUDIO_SAMPLE_RATE)
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    let bits = attrs
        .get(&attr::AUDIO_SAMPLE_SIZE)
        .and_then(|s| s.parse::<u8>().ok())
        .unwrap_or(0);

    let flags = attrs
        .get(&attr::STREAM_FLAGS)
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    let mkv_flags = attrs
        .get(&attr::MKV_FLAGS)
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let forced = (flags & stream_flags::FORCED_SUBTITLES != 0)
        || mkv_flags.contains('f')
        || tree.to_ascii_lowercase().contains("forced only");
    let commentary = (flags
        & (stream_flags::DIRECTORS_COMMENTS | stream_flags::ALTERNATE_DIRECTORS_COMMENTS)
        != 0)
        || name.to_ascii_lowercase().contains("commentary");
    let default = mkv_flags.contains('d');

    // MakeMKV names plain tracks after their channels, which the layout says already.
    let plain = matches!(name.trim().to_ascii_lowercase().as_str(), "mono" | "stereo") || name.trim().to_ascii_lowercase().starts_with("surround ");
    let note = if !name.is_empty() && !plain {
        name.to_owned()
    } else if flags & stream_flags::CORE_AUDIO != 0 {
        "Core of the track above".to_owned()
    } else if flags & stream_flags::FOR_VISUALLY_IMPAIRED != 0 {
        "Audio description".to_owned()
    } else {
        String::new()
    };

    Stream {
        index,
        kind,
        id: index,
        codec,
        language,
        width,
        height,
        frame_rate,
        aspect,
        hdr,
        channels,
        layout,
        sample_rate,
        bits,
        forced,
        commentary,
        default,
        derived: flags & (stream_flags::CORE_AUDIO | stream_flags::DERIVED_STREAM) != 0,
        note,
    }
}

fn normalize_codec(id: &str, short: &str, long: &str, name: &str, tree: &str) -> String {
    let combined = format!("{id} {short} {long} {name} {tree}").to_ascii_lowercase();
    if id.eq_ignore_ascii_case("V_MPEGH/ISO/HEVC") || combined.contains("hevc") || combined.contains("h.265") {
        return "HEVC".to_owned();
    }
    if id.eq_ignore_ascii_case("V_MPEG4/ISO/AVC") || combined.contains("mpeg4-avc") || combined.contains("h.264") {
        return "H.264".to_owned();
    }
    if id.eq_ignore_ascii_case("V_MPEG2") || combined.contains("mpeg2") || combined.contains("mpeg-2") {
        return "MPEG-2".to_owned();
    }
    if id.eq_ignore_ascii_case("V_MS/VFW/FOURCC") || combined.contains("vc-1") || combined.contains("vc1") {
        return "VC-1".to_owned();
    }
    if id.eq_ignore_ascii_case("A_TRUEHD") || combined.contains("truehd") {
        return if combined.contains("atmos") {
            "TrueHD Atmos".to_owned()
        } else {
            "TrueHD".to_owned()
        };
    }
    if combined.contains("dts-hd ma") || combined.contains("dts-hd master") {
        return "DTS-HD MA".to_owned();
    }
    if combined.contains("dts-hd hra") || combined.contains("dts-hd high") {
        return "DTS-HD HRA".to_owned();
    }
    if id.eq_ignore_ascii_case("A_DTS") || combined.contains("dts") {
        return "DTS".to_owned();
    }
    if id.eq_ignore_ascii_case("A_EAC3") || combined.contains("dd+") || combined.contains("e-ac-3") {
        return "E-AC-3".to_owned();
    }
    if id.eq_ignore_ascii_case("A_AC3") || combined.contains("dd ") || combined.contains("ac-3") || short.eq_ignore_ascii_case("DD") {
        return "AC-3".to_owned();
    }
    if id.starts_with("A_PCM") || combined.contains("lpcm") || combined.contains("pcm") {
        return "LPCM".to_owned();
    }
    if id.eq_ignore_ascii_case("A_FLAC") || combined.contains("flac") {
        return "FLAC".to_owned();
    }
    if id.eq_ignore_ascii_case("S_HDMV/PGS") || combined.contains("pgs") {
        return "PGS".to_owned();
    }
    if id.eq_ignore_ascii_case("S_VOBSUB") || combined.contains("vobsub") {
        return "VobSub".to_owned();
    }
    if !short.is_empty() {
        short.to_owned()
    } else if !long.is_empty() {
        long.to_owned()
    } else {
        id.to_owned()
    }
}

fn detect_hdr(long: &str, name: &str, tree: &str) -> String {
    let combined = format!("{long} {name} {tree}").to_ascii_lowercase();
    if combined.contains("dolby vision") || combined.contains("dovi") {
        "Dolby Vision".to_owned()
    } else if combined.contains("hdr10+") {
        "HDR10+".to_owned()
    } else if combined.contains("hdr10") || combined.contains("hdr") {
        "HDR10".to_owned()
    } else {
        String::new()
    }
}

fn normalize_layout(raw: &str, channels: u8) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with("7.1") {
        "7.1".to_owned()
    } else if lower.starts_with("5.1") {
        "5.1".to_owned()
    } else if lower.contains("stereo") || lower == "2.0" {
        "Stereo".to_owned()
    } else if lower.contains("mono") || lower == "1.0" {
        "Mono".to_owned()
    } else if !raw.is_empty() {
        raw.to_owned()
    } else {
        default_layout(channels)
    }
}

fn default_layout(channels: u8) -> String {
    match channels {
        1 => "Mono".to_owned(),
        2 => "Stereo".to_owned(),
        6 => "5.1".to_owned(),
        8 => "7.1".to_owned(),
        _ => String::new(),
    }
}

fn parse_dimensions(s: &str) -> Option<(u32, u32)> {
    let (w, h) = s.trim().split_once('x').or_else(|| s.trim().split_once('X'))?;
    Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
}

fn parse_frame_rate(s: &str) -> Option<f64> {
    // Handles both "23.976 (24000/1001)" and "25" or "29.97".
    if let Some((_, paren)) = s.split_once('(')
        && let Some((ratio, _)) = paren.split_once(')')
        && let Some((num, den)) = ratio.split_once('/')
        && let (Ok(n), Ok(d)) = (num.trim().parse::<f64>(), den.trim().parse::<f64>())
        && d > 0.0
    {
        return Some(n / d);
    }
    s.split_whitespace().next()?.parse::<f64>().ok()
}

fn parse_hms(s: &str) -> Option<Duration> {
    let parts: Vec<&str> = s.trim().split(':').collect();
    match parts.as_slice() {
        [h, m, sec] => {
            let h: u64 = h.parse().ok()?;
            let m: u64 = m.parse().ok()?;
            let sec: f64 = sec.parse().ok()?;
            Some(Duration::from_secs_f64((h * 3600 + m * 60) as f64 + sec))
        }
        [m, sec] => {
            let m: u64 = m.parse().ok()?;
            let sec: f64 = sec.parse().ok()?;
            Some(Duration::from_secs_f64((m * 60) as f64 + sec))
        }
        _ => None,
    }
}

fn parse_angle_info(s: &str) -> (u8, u8) {
    if let Some((a, b)) = s.trim().split_once('/') {
        let angle = a.trim().parse::<u8>().unwrap_or(1);
        let angles = b.trim().parse::<u8>().unwrap_or(angle.max(1));
        return (angle.max(1), angles.max(1));
    }
    let n = s.trim().parse::<u8>().unwrap_or(1).max(1);
    (n, n)
}

fn synthesize_chapters(count: usize, duration: Duration) -> Vec<Duration> {
    if count == 0 {
        return Vec::new();
    }
    let total_secs = duration.as_secs_f64();
    (0..count)
        .map(|i| {
            if i == 0 || total_secs <= 0.0 {
                Duration::ZERO
            } else {
                Duration::from_secs_f64(total_secs * (i as f64) / (count as f64))
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_BD_SCAN: &str = r#"
MSG:1005,0,1,"MakeMKV v1.17.7 linux(x64-release) started","%1 started","MakeMKV v1.17.7 linux(x64-release)"
DRV:0,2,999,12,"BD-RE HL-DT-ST BD-RE WH16NS60 1.02","SAMPLE_MOVIE_DISC_1","/dev/sr0"
PRGT:5018,0,"Scanning CD-ROM devices"
PRGC:5018,0,"Opening Blu-ray disc"
PRGV:32768,32768,65536
MSG:3307,0,0,"File 00800.mpls was added as title #0","File %1 was added as title #%2","00800.mpls","0"
TCOUT:2
CINFO:1,6209,"Blu-ray disc"
CINFO:2,0,"Sample Movie"
CINFO:32,0,"SAMPLE_MOVIE_DISC_1"
TINFO:0,2,0,"Sample Movie"
TINFO:0,8,0,"16"
TINFO:0,9,0,"2:08:15"
TINFO:0,10,0,"28.4 GB"
TINFO:0,11,0,"30494269440"
TINFO:0,16,0,"00800.mpls"
TINFO:0,25,0,"3"
TINFO:0,26,0,"55,56,57"
TINFO:0,27,0,"Sample_Movie_t00.mkv"
SINFO:0,0,1,6201,"Video"
SINFO:0,0,5,0,"V_MPEG4/ISO/AVC"
SINFO:0,0,6,0,"Mpeg4"
SINFO:0,0,7,0,"Mpeg4 AVC High@L4.1"
SINFO:0,0,19,0,"1920x1080"
SINFO:0,0,20,0,"16:9"
SINFO:0,0,21,0,"23.976 (24000/1001)"
SINFO:0,1,1,6202,"Audio"
SINFO:0,1,3,0,"eng"
SINFO:0,1,4,0,"English"
SINFO:0,1,5,0,"A_TRUEHD"
SINFO:0,1,6,0,"TrueHD"
SINFO:0,1,7,0,"TrueHD Atmos 7.1"
SINFO:0,1,14,0,"8"
SINFO:0,1,17,0,"48000"
SINFO:0,1,18,0,"24"
SINFO:0,1,38,0,"d"
SINFO:0,1,40,0,"7.1"
SINFO:0,2,1,6202,"Audio"
SINFO:0,2,2,0,"Director's \"Special\" Commentary"
SINFO:0,2,3,0,"eng"
SINFO:0,2,5,0,"A_AC3"
SINFO:0,2,6,0,"DD"
SINFO:0,2,14,0,"2"
SINFO:0,2,22,0,"1"
SINFO:0,2,40,0,"stereo"
SINFO:0,3,1,6203,"Subtitles"
SINFO:0,3,3,0,"eng"
SINFO:0,3,5,0,"S_HDMV/PGS"
SINFO:0,3,6,0,"HDMV PGS"
SINFO:0,3,22,0,"4096"
SINFO:0,3,38,0,"f"
TINFO:1,2,0,"Making Of"
TINFO:1,8,0,"2"
TINFO:1,9,0,"0:04:30"
TINFO:1,11,0,"524288000"
TINFO:1,16,0,"00012.mpls"
TINFO:1,26,0,"99"
SOME_FUTURE_TAG:1,2,"ignored safely"
"#;

    /// A stand-in for MakeMKV that knows one drive and writes what the real one would.
    #[cfg(unix)]
    #[test]
    fn backup_names_the_drive_and_checks_the_result() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("mrr-mkv-backup-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("makemkvcon");
        let body = r#"#!/bin/sh
echo "$@" >> "$(dirname "$0")/calls"
case "$*" in
*info*) echo 'DRV:0,2,999,1,"A DRIVE","","/dev/sr7"'; echo 'DRV:3,2,999,1,"A DRIVE","DISC","/dev/sr1"' ;;
*nothing*) ;;
*.iso) for last; do :; done; echo image > "$last" ;;
*) for last; do :; done; mkdir -p "$last/BDMV" ;;
esac
"#;
        std::fs::write(&script, body).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let tool = Tool::new(&script, "test");
        let run = |drive: &str, name: &str| {
            let target = dir.join(name);
            backup(&tool, &Source::Drive(drive.into()), &target, &|_: Event| {}, &CancelToken::new()).map(|()| target)
        };
        assert!(run("/dev/sr1", "disc.iso").unwrap().is_file());
        assert!(run("/dev/sr1", "disc").unwrap().join("BDMV").is_dir());
        assert!(run("/dev/sr1", "nothing").is_err(), "no copy is not a success");
        assert!(run("/dev/sr2", "other").is_err(), "an unknown drive");
        let calls = std::fs::read_to_string(dir.join("calls")).unwrap();
        assert!(calls.contains("--decrypt backup disc:3 "), "{calls}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn parses_robot_lines_and_csv_escapes() {
        let fields = parse_csv_fields(r#"0,2,0,"Director's \"Special\" Cut, Part 1","plain""#);
        assert_eq!(
            fields,
            vec!["0", "2", "0", "Director's \"Special\" Cut, Part 1", "plain"]
        );

        assert!(matches!(
            parse_line("SOME_FUTURE_TAG:1,2,\"ignored\""),
            RobotLine::Unknown(_)
        ));
        assert_eq!(
            parse_line("PRGV:100,200,65536"),
            RobotLine::Prgv { current: 100, total: 200, max: 65536 }
        );
    }

    #[test]
    fn builds_disc_with_streams_flags_and_ranking() {
        let lines: Vec<RobotLine> = SAMPLE_BD_SCAN
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(parse_line)
            .collect();
        let disc = build_disc_from_lines(&lines);

        assert_eq!(disc.kind, DiscKind::BluRay);
        assert_eq!(disc.engine, "makemkv");
        assert_eq!(disc.label, "SAMPLE_MOVIE_DISC_1");
        assert_eq!(disc.name, "Sample Movie");
        assert_eq!(disc.titles.len(), 2);

        let main = &disc.titles[0];
        assert!(main.main);
        assert_eq!(main.origin, "00800.mpls");
        assert_eq!(main.duration, Duration::from_secs(2 * 3600 + 8 * 60 + 15));
        assert_eq!(main.chapters.len(), 16);
        assert_eq!(main.segments, "55,56,57");
        assert_eq!(main.streams.len(), 4);

        let v = &main.streams[0];
        assert_eq!(v.kind, StreamKind::Video);
        assert_eq!(v.codec, "H.264");
        assert_eq!((v.width, v.height), (1920, 1080));
        assert!((v.frame_rate - 24000.0 / 1001.0).abs() < 0.001);

        let a1 = &main.streams[1];
        assert_eq!(a1.codec, "TrueHD Atmos");
        assert_eq!(a1.channels, 8);
        assert_eq!(a1.layout, "7.1");
        assert_eq!(a1.sample_rate, 48000);
        assert_eq!(a1.bits, 24);
        assert!(a1.default);

        let a2 = &main.streams[2];
        assert_eq!(a2.codec, "AC-3");
        assert!(a2.commentary);
        assert_eq!(a2.note, "Director's \"Special\" Commentary");

        let sub = &main.streams[3];
        assert_eq!(sub.kind, StreamKind::Subtitle);
        assert_eq!(sub.codec, "PGS");
        assert!(sub.forced);

        let extra = &disc.titles[1];
        assert!(!extra.main);
        assert_eq!(extra.reason, "Short extra");
    }

    #[test]
    fn maps_failure_messages_to_helpful_errors() {
        let need = |text: &str, success: bool| match classify_failure(&[(0, 0, text.to_owned())], success, &[]) {
            Some(Error::Blocked { need, .. }) => Some(need),
            _ => None,
        };
        // The texts are MakeMKV's own.
        let too_old = "This application version is too old. Please download the latest version at http://www.makemkv.com/ or enter a registration key to continue using the current version.";
        assert_eq!(need(too_old, true), Some(Need::MakeMkvTooOld));
        assert_eq!(need("Evaluation period has expired, shareware functionality unavailable.", true), Some(Need::TrialOver));
        assert_eq!(need("Evaluation period not started, shareware functionality unavailable.", true), Some(Need::TrialNotStarted));
        assert_eq!(need("LibreDrive compatible drive is required to open this disc - video can't be decrypted.", true), Some(Need::Drive4k));
        // These come up on DVDs that open fine as well.
        let ended = "Evaluation version, evaluation period expired 12 day(s) ago";
        let removed = "Your temporary key has expired and was removed. Please restart the application.";
        assert_eq!((need(ended, true), need(ended, false)), (None, Some(Need::TrialOver)));
        assert_eq!((need(removed, true), need(removed, false)), (None, Some(Need::KeyExpired)));
        assert_eq!(need("Evaluation version, 30 day(s) out of 30 remaining", false), None);
        assert_eq!(need("Using LibreDrive mode (v06.2 id=1A2B)", true), None);

        let nodisc = vec![(3002, 0x200, "No disc inserted".to_owned())];
        assert!(matches!(classify_failure(&nodisc, false, &[]), Some(Error::NoDisc)));

        let aacs = vec![(
            3303,
            0x200,
            "The volume key is unknown for this disc - video can't be decrypted".to_owned(),
        )];
        assert!(matches!(
            classify_failure(&aacs, false, &[]),
            Some(Error::Protected { .. })
        ));
    }

    #[test]
    fn formats_all_source_variants() {
        assert_eq!(source_spec(&Source::Drive("/dev/sr0".into())), "dev:/dev/sr0");
        assert_eq!(source_spec(&Source::Iso(PathBuf::from("/tmp/a.iso"))), "iso:/tmp/a.iso");
        assert_eq!(source_spec(&Source::Folder(PathBuf::from("/tmp/BDMV"))), "file:/tmp/BDMV");
    }

    #[test]
    fn upgrades_2160p_hevc_to_uhd_and_forwards_prgv_progress() {
        let lines = vec![
            parse_line(r#"CINFO:1,6209,"Blu-ray disc""#),
            parse_line(r#"CINFO:32,0,"DUNE_UHD_4K""#),
            parse_line(r#"TINFO:0,9,0,"2:35:00""#),
            parse_line(r#"TINFO:0,11,0,"68000000000""#),
            parse_line(r#"SINFO:0,0,1,6201,"Video""#),
            parse_line(r#"SINFO:0,0,5,0,"V_MPEGH/ISO/HEVC""#),
            parse_line(r#"SINFO:0,0,7,0,"HEVC Main10 HDR10""#),
            parse_line(r#"SINFO:0,0,19,0,"3840x2160""#),
        ];
        let disc = build_disc_from_lines(&lines);
        assert_eq!(disc.kind, DiscKind::UltraHd);
        assert_eq!(disc.name, "Dune");
        assert_eq!(disc.titles[0].streams[0].hdr, "HDR10");

        let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let ev_ref = std::sync::Arc::clone(&events);
        let sink = move |ev: Event| ev_ref.lock().unwrap().push(ev);
        let mut throttle = ProgressThrottle::new();
        let mut msgs = Vec::new();
        forward_robot_event(
            &RobotLine::Prgv { current: 32768, total: 16384, max: 65536 },
            &sink,
            &mut throttle,
            &mut msgs,
        );
        let captured = events.lock().unwrap();
        assert_eq!(captured.len(), 1);
        match captured[0] {
            Event::Progress(p) => {
                assert_eq!(p.done, 16384);
                assert_eq!(p.total, 65536);
                assert!((p.fraction() - 0.25).abs() < 0.001);
            }
            ref other => panic!("expected Progress, got {other:?}"),
        }
    }

    #[test]
    fn drives_are_found_by_device_not_by_order() {
        let lines = [
            r#"DRV:0,2,999,0,"BD-R-SRM CDEmu CD-ROM 1.0","","/dev/sr1""#,
            r#"DRV:1,2,999,12,"BD-RE","SAMPLE","/dev/sr0""#,
            r#"DRV:2,2,999,1,"DVD","SAMPLE","D:""#,
            r#"DRV:3,256,999,0,"","","""#,
        ]
        .map(String::from);
        assert_eq!(find_disc_number(&lines, "/dev/sr0"), Some(1));
        assert_eq!(find_disc_number(&lines, r"\\.\D:"), Some(2));
        assert_eq!(find_disc_number(&lines, "/dev/sr7"), None);
    }
}
