//! Asks MakeMKV about itself: its version, its licence and the drives it sees.
//!
//! `makemkvcon guiserver` answers the questions MakeMKV's own window asks. The numbers used here are published in
//! `aproxy.h` and `apdefs.h` of the makemkv-oss package, which their author placed into the public domain. Only
//! questions are asked: nothing is opened, changed or unlocked this way.
use crate::tools::{Tool, prepare_command};
use mrr_core::{Error, Result};
use std::io::{Read, Write};
use std::process::Stdio;
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::Duration;

const PROTOCOL: &str = "A0001+std";

// Commands to MakeMKV, answers from it, and calls it makes back while it works on a command.
const DONE: u8 = 1;
const CLIENT_DONE: u8 = 2;
const SIGNAL_EXIT: u8 = 3;
const ON_IDLE: u8 = 4;
const UPDATE_DRIVES: u8 = 17;
const GET_STRING: u8 = 32;
const BACK_UPDATE_DRIVE: u8 = 194;
const BACK_MESSAGE: u8 = 200;
const BACK_DIALOG: u8 = 206;

const NO_DRIVE: u32 = 256;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub version: String,
    /// "Freeware" without a key.
    pub key: String,
    pub key_until: String,
    /// "Not started", "Started" or how it ended.
    pub trial: String,
    /// When this version stops working without a key.
    pub works_until: String,
    pub stopped: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Licence {
    /// The kind of key, and until when it is good if it runs out.
    Key { kind: String, until: String },
    Trial { until: String },
    TrialNotStarted,
    TrialOver,
    TooOld,
}

impl std::fmt::Display for Licence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let until = |text: &str| if text.is_empty() { String::new() } else { format!(", until {text}") };
        match self {
            Self::Key { kind, until: end } => write!(f, "There is a key ({kind}){}.", until(end)),
            Self::Trial { until: end } => write!(f, "The free trial is running{}. DVDs stay free after it.", until(end)),
            Self::TrialNotStarted => f.write_str("No key. DVDs are free. The first Blu-ray or 4K disc starts a free trial of 30 days."),
            Self::TrialOver => f.write_str("The free trial is over. DVDs still work; Blu-ray and 4K discs need a key."),
            Self::TooOld => f.write_str("This version has stopped working. Update it or enter a key."),
        }
    }
}

impl Status {
    pub fn licence(&self) -> Licence {
        let has = |text: &str, word: &str| text.to_ascii_lowercase().contains(word);
        if self.stopped {
            Licence::TooOld
        } else if !self.key.is_empty() && !has(&self.key, "freeware") && !has(&self.key, "evaluation") {
            Licence::Key { kind: self.key.clone(), until: self.key_until.clone() }
        } else if has(&self.trial, "expired") || has(&self.trial, "ended") {
            Licence::TrialOver
        } else if self.trial.is_empty() || has(&self.trial, "not started") {
            Licence::TrialNotStarted
        } else {
            Licence::Trial { until: self.key_until.clone() }
        }
    }
}

/// What MakeMKV knows about a drive.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DriveReport {
    pub device: String,
    pub name: String,
    /// "LibreDrive Information" and the lines under it, as MakeMKV words them.
    pub details: Vec<String>,
}

/// What a drive can do with 4K discs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reads4k {
    Yes,
    /// The hardware could, but its firmware keeps the data back.
    WithOtherFirmware,
    No,
    Unknown,
}

impl std::fmt::Display for Reads4k {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Yes => "Ready for 4K discs",
            Self::WithOtherFirmware => "Not ready for 4K discs. It might be with other firmware",
            Self::No => "Does not read 4K discs. Blu-rays and DVDs are fine",
            Self::Unknown => "MakeMKV does not say whether it reads 4K discs",
        })
    }
}

impl DriveReport {
    /// Goes by the state of LibreDrive and the drive's chipset platform.
    ///
    /// Older Blu-ray platforms such as MediaTek MT1939 and MT1909 support LibreDrive for standard
    /// DVDs and Blu-rays, but their hardware physically cannot read 4K Ultra HD discs.
    pub fn reads_4k(&self) -> Reads4k {
        let platform = self
            .details
            .iter()
            .find_map(|line| line.strip_prefix("Drive platform:"))
            .map(str::trim);
        if platform.is_some_and(|p| p.eq_ignore_ascii_case("MT1939") || p.eq_ignore_ascii_case("MT1909")) {
            return Reads4k::No;
        }
        let Some(status) = self.details.iter().find_map(|line| line.strip_prefix("Status:")) else { return Reads4k::Unknown };
        let status = status.to_ascii_lowercase();
        if status.trim() == "enabled" {
            Reads4k::Yes
        } else if status.contains("not possible") || status.contains("unlikely") || status.contains("not supported") {
            Reads4k::No
        } else if status.contains("possible") {
            Reads4k::WithOtherFirmware
        } else {
            Reads4k::Unknown
        }
    }
}

struct Link<R, W> {
    from: R,
    to: W,
    drives: Vec<DriveReport>,
}

impl<R: Read, W: Write> Link<R, W> {
    fn start(from: R, to: W) -> Result<Self> {
        let mut link = Self { from, to, drives: Vec::new() };
        let mut hello = Vec::new();
        while hello.last() != Some(&b'$') {
            if hello.len() > 256 {
                return Err(Error::other("MakeMKV gave an unknown greeting"));
            }
            hello.push(link.byte()?);
        }
        if !hello.starts_with(b"A0001:") {
            return Err(Error::other("this MakeMKV speaks a newer language"));
        }
        while link.byte()? != 0xaa {}
        link.to.write_all(&[0xbb])?;
        link.to.flush()?;
        Ok(link)
    }

    fn byte(&mut self) -> Result<u8> {
        let mut byte = [0];
        self.from.read_exact(&mut byte)?;
        Ok(byte[0])
    }

    fn send(&mut self, command: u8, args: &[u32]) -> Result<()> {
        // A command without anything to go with it is a single byte.
        if args.is_empty() && command < 0x10 {
            self.to.write_all(&[0xf0 | command])?;
        } else {
            let mut packet = (u32::from(command) << 24 | (args.len() as u32) << 16).to_le_bytes().to_vec();
            packet.extend(args.iter().flat_map(|a| a.to_le_bytes()));
            self.to.write_all(&packet)?;
        }
        self.to.flush()?;
        Ok(())
    }

    fn receive(&mut self) -> Result<(u8, Vec<u32>, Vec<u8>)> {
        let first = self.byte()?;
        if first >= 0xf0 {
            return Ok((first - 0xf0, Vec::new(), Vec::new()));
        }
        let mut head = [first, 0, 0, 0];
        self.from.read_exact(&mut head[1..])?;
        let head = u32::from_le_bytes(head);
        let mut args = vec![0; (head >> 16 & 0xff) as usize * 4];
        self.from.read_exact(&mut args)?;
        let mut data = vec![0; (head & 0xffff) as usize];
        self.from.read_exact(&mut data)?;
        Ok(((head >> 24) as u8, args.as_chunks::<4>().0.iter().map(|a| u32::from_le_bytes(*a)).collect(), data))
    }

    fn call(&mut self, command: u8, args: &[u32]) -> Result<(Vec<u32>, Vec<u8>)> {
        self.send(command, args)?;
        loop {
            let (command, args, data) = self.receive()?;
            match command {
                DONE => return Ok((args, data)),
                BACK_UPDATE_DRIVE => {
                    self.drives.extend(drive_report(&args, &data));
                    self.send(CLIENT_DONE, &[])?;
                }
                // 1 is "no" to whatever it asks.
                BACK_MESSAGE => self.send(CLIENT_DONE, &[1])?,
                BACK_DIALOG => self.send(CLIENT_DONE, &[u32::MAX])?,
                _ => self.send(CLIENT_DONE, &[])?,
            }
        }
    }

    fn string(&mut self, id: u32) -> Result<String> {
        let (args, data) = self.call(GET_STRING, &[id, 0, 0])?;
        let text = data.split(|b| *b == 0).next().unwrap_or_default();
        Ok(if args.first() == Some(&0) { String::new() } else { String::from_utf8_lossy(text).into_owned() })
    }

    fn status(&mut self) -> Result<Status> {
        Ok(Status {
            version: self.string(1)?,
            key: self.string(4)?,
            key_until: self.string(6)?,
            trial: self.string(7)?,
            works_until: self.string(8)?,
            stopped: self.string(13)? == "y",
        })
    }
}

fn drive_report(args: &[u32], data: &[u8]) -> Option<DriveReport> {
    let &[_, names, state, _, size] = args.get(..5)?.as_array()?;
    if state == NO_DRIVE {
        return None;
    }
    // Up to three names come first. The drive's holds its serial number, which is nobody's business.
    let mut rest = data;
    let mut name = |bit: u32| {
        if names & bit == 0 {
            return String::new();
        }
        let end = rest.iter().position(|b| *b == 0).unwrap_or(rest.len());
        let text = String::from_utf8_lossy(&rest[..end]).into_owned();
        rest = rest.get(end + 1..).unwrap_or_default();
        text
    };
    let (_drive, _disc, device) = (name(1), name(2), name(4));
    let list = rest.get(..size as usize).unwrap_or(rest);
    let details = String::from_utf8_lossy(info_item(list, DRIVE_TEXT).unwrap_or_default());
    let details = details.trim_end_matches('\0').lines().map(|l| l.trim().to_owned()).filter(|l| !l.is_empty()).collect();
    let inquiry = info_item(list, INQUIRY).unwrap_or_default();
    let words = |field: std::ops::Range<usize>| String::from_utf8_lossy(inquiry.get(field).unwrap_or_default()).split_whitespace().collect::<Vec<_>>().join(" ");
    let model = format!("{} {}", words(8..16), words(16..32));
    Some(DriveReport { name: if model.trim().is_empty() { device.clone() } else { model }, device, details })
}

/// The drive's answer to INQUIRY: maker and model at fixed places.
const INQUIRY: u32 = 0x0100_0000;
/// Text MakeMKV shows about the drive.
const DRIVE_TEXT: u32 = 0x0510_2210;

/// The list is made of an id, a size and that many bytes, over and over.
fn info_item(mut list: &[u8], wanted: u32) -> Option<&[u8]> {
    while let Some((head, rest)) = list.split_first_chunk::<8>() {
        let [id, size] = [&head[..4], &head[4..]].map(|b| u32::from_be_bytes(b.try_into().unwrap_or_default()));
        let item = rest.get(..size as usize)?;
        if id == wanted {
            return Some(item);
        }
        list = &rest[size as usize..];
    }
    None
}

fn ask<T: Send + 'static>(tool: &Tool, limit: Duration, work: impl FnOnce(&mut Link<std::process::ChildStdout, std::process::ChildStdin>) -> Result<T> + Send + 'static) -> Result<T> {
    let mut child = prepare_command(&tool.path, &tool.args(&["guiserver", PROTOCOL])).stdin(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let (Some(from), Some(to)) = (child.stdout.take(), child.stdin.take()) else { return Err(Error::other("MakeMKV did not start")) };
    let (sender, receiver) = channel();
    std::thread::spawn(move || {
        let answer = Link::start(from, to).and_then(|mut link| {
            let answer = work(&mut link)?;
            let _ = link.send(SIGNAL_EXIT, &[]);
            Ok(answer)
        });
        let _ = sender.send(answer);
    });
    let answer = match receiver.recv_timeout(limit) {
        Ok(answer) => answer,
        Err(RecvTimeoutError::Timeout) => Err(Error::other("MakeMKV did not answer")),
        Err(RecvTimeoutError::Disconnected) => Err(Error::other("MakeMKV stopped answering")),
    };
    let _ = child.kill();
    let _ = child.wait();
    answer
}

/// MakeMKV's version and licence. Takes a tenth of a second and touches no drive.
pub fn status(tool: &Tool) -> Result<Status> {
    ask(tool, Duration::from_secs(8), |link| link.status())
}

/// What MakeMKV says about the drives. It looks at each of them, so none may be busy.
pub fn drives(tool: &Tool) -> Result<Vec<DriveReport>> {
    ask(tool, Duration::from_secs(45), |link| {
        link.call(UPDATE_DRIVES, &[0])?;
        for _ in 0..20 {
            link.call(ON_IDLE, &[])?;
            std::thread::sleep(Duration::from_millis(100));
        }
        // A drive is reported again each time more is known.
        let mut last: Vec<DriveReport> = Vec::new();
        for report in std::mem::take(&mut link.drives) {
            last.retain(|r| r.device != report.device);
            last.push(report);
        }
        Ok(last)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn licence(key: &str, trial: &str, stopped: bool) -> Licence {
        Status { key: key.into(), trial: trial.into(), stopped, ..Default::default() }.licence()
    }

    #[test]
    fn licences_are_told_apart() {
        assert_eq!(licence("Freeware", "Not started", false), Licence::TrialNotStarted);
        assert!(matches!(licence("Freeware", "Started", false), Licence::Trial { .. }));
        assert_eq!(licence("Freeware", "Expired", false), Licence::TrialOver);
        assert!(matches!(licence("Personal license", "", false), Licence::Key { .. }));
        assert_eq!(licence("Freeware", "Started", true), Licence::TooOld);
    }

    /// Plays MakeMKV's side: what it sends is read from `from`, what it is sent lands in `to`.
    #[test]
    fn speaks_the_language_of_makemkvs_window() {
        let answer = |text: &str| {
            let mut packet = (1_u32 << 24 | 1 << 16 | (text.len() as u32 + 1)).to_le_bytes().to_vec();
            packet.extend(1_u32.to_le_bytes());
            packet.extend(text.as_bytes());
            packet.push(0);
            packet
        };
        let mut said = b"A0001:-$\xaa".to_vec();
        // It may call back in the middle of a question, with nothing to say or with a drive.
        said.push(0xf0);
        for text in ["v2.1.0", "Freeware", "", "Not started", "", "n"] {
            said.extend(answer(text));
        }
        let mut heard = Vec::new();
        let mut link = Link::start(said.as_slice(), &mut heard).unwrap();
        let status = link.status().unwrap();
        assert_eq!((status.version.as_str(), status.licence()), ("v2.1.0", Licence::TrialNotStarted));
        // The handshake, the first question, and the reply to the interruption.
        assert_eq!(heard[..18], [&[0xbb, 0, 0, 3, 32, 1, 0, 0, 0][..], &[0; 8], &[0xf2]].concat());
    }

    #[test]
    fn broken_answers_are_errors() {
        for bad in [&b""[..], b"B0001:-$", b"A0001:-$", b"A0001:-$\xaa\x05"] {
            let result = Link::start(bad, Vec::new()).and_then(|mut link| link.status());
            assert!(result.is_err());
        }
        assert!(Link::start([b'x'; 1000].as_slice(), Vec::new()).is_err());
    }

    #[test]
    fn a_drive_is_described_without_its_serial_number() {
        let item = |id: u32, data: &[u8]| [&id.to_be_bytes()[..], &(data.len() as u32).to_be_bytes(), data].concat();
        let report = |status: &str, platform: &str| {
            let text = format!("LibreDrive Information\nStatus: {status}\nDrive platform: {platform}\n\0");
            let list = [item(INQUIRY, b"\x05\x80\x052[\0\0\0HL-DT-STBD-RE  WH14NS40 1.03N0A09A0KSECRET"), item(DRIVE_TEXT, text.as_bytes())].concat();
            let data = [&b"BD-RE HL-DT-ST BD-RE  WH14NS40 1.03 KSECRET\0\0/dev/sr0\0"[..], &list].concat();
            drive_report(&[0, 7, 2, 0, list.len() as u32], &data).unwrap()
        };
        let drive = report("Enabled", "MT1959");
        assert_eq!((drive.device.as_str(), drive.name.as_str()), ("/dev/sr0", "HL-DT-ST BD-RE WH14NS40"));
        assert!(!format!("{drive:?}").contains("SECRET"));
        assert_eq!(drive.reads_4k(), Reads4k::Yes);
        assert_eq!(report("Enabled", "MT1939").reads_4k(), Reads4k::No);
        assert_eq!(report("Enabled", "MT1909").reads_4k(), Reads4k::No);
        assert_eq!(report("Possible, not yet enabled", "MT1959").reads_4k(), Reads4k::WithOtherFirmware);
        assert_eq!(report("Possible, but very unlikely to happen", "MT1959").reads_4k(), Reads4k::No);
        assert_eq!(DriveReport::default().reads_4k(), Reads4k::Unknown);
        assert_eq!(drive_report(&[1, 0, NO_DRIVE, 0, 0], &[]), None);
    }
}
