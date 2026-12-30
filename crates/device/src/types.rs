use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;

/// Metadata and capabilities of an optical drive discovered on the host.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriveInfo {
    /// Platform device path (`/dev/sr0`, `\\.\D:`, or `/dev/disk4`).
    pub path: String,
    /// SCSI INQUIRY vendor string, trimmed.
    pub vendor: String,
    /// SCSI INQUIRY product identification, trimmed.
    pub model: String,
    /// SCSI INQUIRY firmware revision, trimmed.
    pub firmware: String,
    /// Whether the drive advertises CD read capability.
    pub reads_cd: bool,
    /// Whether the drive advertises DVD read capability.
    pub reads_dvd: bool,
    /// Whether the drive advertises Blu-ray read capability.
    pub reads_bd: bool,
    /// Mount point or volume root if the inserted medium is mounted by the OS.
    pub mount_point: Option<PathBuf>,
}

impl DriveInfo {
    /// Human-readable `"VENDOR MODEL"` label, falling back to `path` if both are empty.
    pub fn display_name(&self) -> String {
        let joined = format!("{} {}", self.vendor, self.model);
        let trimmed = joined.trim();
        if trimmed.is_empty() {
            self.path.clone()
        } else {
            trimmed.to_owned()
        }
    }
}

/// Physical readiness of media inside a drive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MediaState {
    Ready,
    NoDisc,
    TrayOpen,
    Loading,
    /// A disc is present in the closed tray, but the drive firmware rejected it as incompatible or unrecognized.
    Incompatible,
}

impl fmt::Display for MediaState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ready => f.write_str("Ready"),
            Self::NoDisc => f.write_str("No disc"),
            Self::TrayOpen => f.write_str("Tray open"),
            Self::Loading => f.write_str("Loading"),
            Self::Incompatible => f.write_str("Incompatible disc"),
        }
    }
}

/// MMC DVD profile codes (`GET CONFIGURATION` current profile).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DvdProfile {
    Rom,
    R,
    Ram,
    RwRestricted,
    RwSequential,
    RDlSequential,
    RDlJump,
    RwDl,
    Download,
    PlusRw,
    PlusR,
    PlusRwDl,
    PlusRDl,
}

impl DvdProfile {
    pub fn code(self) -> u16 {
        match self {
            Self::Rom => 0x0010,
            Self::R => 0x0011,
            Self::Ram => 0x0012,
            Self::RwRestricted => 0x0013,
            Self::RwSequential => 0x0014,
            Self::RDlSequential => 0x0015,
            Self::RDlJump => 0x0016,
            Self::RwDl => 0x0017,
            Self::Download => 0x0018,
            Self::PlusRw => 0x001A,
            Self::PlusR => 0x001B,
            Self::PlusRwDl => 0x002A,
            Self::PlusRDl => 0x002B,
        }
    }
}

impl fmt::Display for DvdProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::Rom => "DVD-ROM",
            Self::R => "DVD-R",
            Self::Ram => "DVD-RAM",
            Self::RwRestricted => "DVD-RW (Restricted Overwrite)",
            Self::RwSequential => "DVD-RW (Sequential)",
            Self::RDlSequential => "DVD-R DL (Sequential)",
            Self::RDlJump => "DVD-R DL (Layer Jump)",
            Self::RwDl => "DVD-RW DL",
            Self::Download => "DVD-R Download",
            Self::PlusRw => "DVD+RW",
            Self::PlusR => "DVD+R",
            Self::PlusRwDl => "DVD+RW DL",
            Self::PlusRDl => "DVD+R DL",
        };
        f.write_str(s)
    }
}

/// MMC Blu-ray profile codes (`GET CONFIGURATION` current profile).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BdProfile {
    Rom,
    RSrm,
    RRrm,
    Re,
}

impl BdProfile {
    pub fn code(self) -> u16 {
        match self {
            Self::Rom => 0x0040,
            Self::RSrm => 0x0041,
            Self::RRrm => 0x0042,
            Self::Re => 0x0043,
        }
    }
}

impl fmt::Display for BdProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::Rom => "BD-ROM",
            Self::RSrm => "BD-R (SRM)",
            Self::RRrm => "BD-R (RRM)",
            Self::Re => "BD-RE",
        };
        f.write_str(s)
    }
}

/// Current medium profile reported by `GET CONFIGURATION` (or platform equivalent).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MediaProfile {
    #[default]
    None,
    CdRom,
    CdR,
    CdRw,
    Dvd(DvdProfile),
    Bd(BdProfile),
    Other(u16),
}

impl MediaProfile {
    /// Decode a 16-bit MMC profile number.
    pub fn from_code(code: u16) -> Self {
        match code {
            0x0000 => Self::None,
            0x0008 => Self::CdRom,
            0x0009 => Self::CdR,
            0x000A => Self::CdRw,
            0x0010 => Self::Dvd(DvdProfile::Rom),
            0x0011 => Self::Dvd(DvdProfile::R),
            0x0012 => Self::Dvd(DvdProfile::Ram),
            0x0013 => Self::Dvd(DvdProfile::RwRestricted),
            0x0014 => Self::Dvd(DvdProfile::RwSequential),
            0x0015 => Self::Dvd(DvdProfile::RDlSequential),
            0x0016 => Self::Dvd(DvdProfile::RDlJump),
            0x0017 => Self::Dvd(DvdProfile::RwDl),
            0x0018 => Self::Dvd(DvdProfile::Download),
            0x001A => Self::Dvd(DvdProfile::PlusRw),
            0x001B => Self::Dvd(DvdProfile::PlusR),
            0x002A => Self::Dvd(DvdProfile::PlusRwDl),
            0x002B => Self::Dvd(DvdProfile::PlusRDl),
            0x0040 => Self::Bd(BdProfile::Rom),
            0x0041 => Self::Bd(BdProfile::RSrm),
            0x0042 => Self::Bd(BdProfile::RRrm),
            0x0043 => Self::Bd(BdProfile::Re),
            other => Self::Other(other),
        }
    }

    pub fn code(self) -> u16 {
        match self {
            Self::None => 0x0000,
            Self::CdRom => 0x0008,
            Self::CdR => 0x0009,
            Self::CdRw => 0x000A,
            Self::Dvd(p) => p.code(),
            Self::Bd(p) => p.code(),
            Self::Other(c) => c,
        }
    }

    pub fn is_cd(self) -> bool {
        matches!(self, Self::CdRom | Self::CdR | Self::CdRw)
    }

    pub fn is_dvd(self) -> bool {
        matches!(self, Self::Dvd(_))
    }

    pub fn is_bd(self) -> bool {
        matches!(self, Self::Bd(_))
    }
}

impl fmt::Display for MediaProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("None"),
            Self::CdRom => f.write_str("CD-ROM"),
            Self::CdR => f.write_str("CD-R"),
            Self::CdRw => f.write_str("CD-RW"),
            Self::Dvd(p) => write!(f, "{p}"),
            Self::Bd(p) => write!(f, "{p}"),
            Self::Other(code) => write!(f, "Profile 0x{code:04X}"),
        }
    }
}
