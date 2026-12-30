//! Watches the drives: which there are, and whether a disc went in or out.
use crate::queue::Resources;
use mrr_core::{Result, SectorReader, Source};
use mrr_device::{Drive, MediaState, list_drives};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayState {
    Open,
    Empty,
    Loaded,
    /// A disc is in the tray, but the drive firmware rejected it as incompatible or unrecognized.
    Incompatible,
    /// A rip or scan is using the drive, so it was not asked.
    Busy,
}

impl TrayState {
    pub fn words(self) -> &'static str {
        match self {
            Self::Open => "tray open",
            Self::Empty => "no disc",
            Self::Loaded => "disc in",
            Self::Incompatible => "unrecognized disc",
            Self::Busy => "busy",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DriveStatus {
    pub path: String,
    pub name: String,
    pub model: String,
    pub tray: TrayState,
    /// Sectors on the disc. A disc swapped between two looks shows only here.
    pub sectors: u64,
}

pub struct Watcher(Arc<AtomicBool>);

impl Drop for Watcher {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn poll(resources: &Resources, last: &[DriveStatus]) -> Vec<DriveStatus> {
    let drives = list_drives().unwrap_or_else(|error| {
        log::warn!("listing drives: {error}");
        Vec::new()
    });
    drives
        .into_iter()
        .map(|info| {
            let source = Source::Drive(info.path.clone());
            let before = last.iter().find(|d| d.path == info.path);
            let known = before.map_or(0, |d| d.sectors);
            let (tray, sectors) = if resources.is_reading(&source) {
                (TrayState::Busy, known)
            } else {
                match Drive::open(&info.path).and_then(|mut drive| Ok((drive.media_state()?, drive.sector_count()))) {
                    Ok((MediaState::Ready, sectors)) => (TrayState::Loaded, sectors),
                    Ok((MediaState::Incompatible, _)) => (TrayState::Incompatible, 0),
                    Ok((MediaState::TrayOpen, _)) => (TrayState::Open, 0),
                    Ok((MediaState::NoDisc | MediaState::Loading, _)) => (TrayState::Empty, 0),
                    Err(error) => {
                        log::debug!("{}: {error}", info.path);
                        // One failed question should not make a loaded disc vanish from the window.
                        (before.map_or(TrayState::Empty, |d| d.tray), known)
                    }
                }
            };
            let model = [info.vendor.trim(), info.model.trim()].join(" ").trim().to_owned();
            let name = model.split_whitespace().collect::<Vec<_>>().join(" ");
            DriveStatus { name: if name.is_empty() { info.path.clone() } else { name }, path: info.path, model, tray, sectors }
        })
        .collect()
}

/// The drives as they are right now.
pub fn look(resources: &Resources) -> Vec<DriveStatus> {
    poll(resources, &[])
}

impl Watcher {
    /// Calls `report` whenever something changed, from a thread of its own.
    pub fn start(resources: Arc<Resources>, report: impl Fn(Vec<DriveStatus>) + Send + 'static) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        std::thread::spawn(move || {
            let mut last = None;
            while !flag.load(Ordering::Relaxed) {
                let now = poll(&resources, last.as_deref().unwrap_or_default());
                if last.as_ref() != Some(&now) {
                    report(now.clone());
                    last = Some(now);
                }
                std::thread::sleep(Duration::from_millis(1500));
            }
        });
        Self(stop)
    }
}

/// What tells this disc from the next one put in the same drive: its size, and the sector that holds a data disc's
/// label and creation time (a hash of it; zero on a disc without one, such as an audio CD). `None` when no disc is ready.
pub fn disc_identity(path: &str) -> Option<(u64, u64)> {
    use std::hash::{Hash, Hasher};
    let mut drive = Drive::open(path).ok()?;
    if drive.media_state().ok()? != MediaState::Ready {
        return None;
    }
    let sectors = drive.sector_count();
    let mut descriptor = vec![0; mrr_core::SECTOR];
    let label = match drive.read_sectors(16, &mut descriptor) {
        Ok(()) => {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            descriptor.hash(&mut hasher);
            hasher.finish()
        }
        Err(_) => 0,
    };
    Some((sectors, label))
}

/// Open or close the tray.
pub fn set_tray(path: &str, open: bool) -> Result<()> {
    let mut drive = Drive::open(path)?;
    if open {
        drive.lock_tray(false).ok();
        drive.eject()
    } else {
        drive.close_tray()
    }
}
