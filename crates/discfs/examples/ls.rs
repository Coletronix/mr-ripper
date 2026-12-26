//! Recursively list a disc image or block device with file sizes and sector extents.
//!
//! Usage:
//!   cargo run -p mrr-discfs --example ls -- <image.iso|/dev/sr0>

use mrr_core::{DiscFs, Result, SECTOR, SectorReader};
use std::env;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::process::ExitCode;

const MAX_DEPTH: usize = 64;

/// Sector reader that also works on block devices where `metadata().len()` is 0.
struct ImageOrDevice {
    file: File,
    sectors: u64,
}

impl ImageOrDevice {
    fn open(path: &Path) -> Result<Self> {
        let mut file = File::open(path)?;
        let meta_len = file.metadata()?.len();
        let bytes = if meta_len > 0 {
            meta_len
        } else {
            // Block devices report 0 from stat(); seeking to EOF yields their byte size.
            file.seek(SeekFrom::End(0))?
        };
        Ok(Self {
            file,
            sectors: bytes / SECTOR as u64,
        })
    }
}

impl SectorReader for ImageOrDevice {
    fn sector_count(&self) -> u64 {
        self.sectors
    }

    fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
        self.file.seek(SeekFrom::Start(lba * SECTOR as u64))?;
        self.file.read_exact(buf)?;
        Ok(())
    }
}

fn walk(fs: &mut dyn DiscFs, dir: &str, depth: usize) -> Result<()> {
    if depth > MAX_DEPTH {
        eprintln!("warning: skipping `{dir}` (max directory depth {MAX_DEPTH} exceeded)");
        return Ok(());
    }

    let entries = fs.list(dir)?;
    for entry in entries {
        let full_path = if dir.is_empty() || dir == "/" {
            format!("/{}", entry.name)
        } else {
            format!("{dir}/{}", entry.name)
        };

        if entry.is_dir {
            println!("d {:>12}  {full_path}/", "-");
            walk(fs, &full_path, depth + 1)?;
        } else {
            let ext_desc = match fs.extents(&full_path)? {
                Some(extents) if !extents.is_empty() => extents
                    .iter()
                    .map(|e| {
                        let sectors = e.bytes.div_ceil(SECTOR as u64);
                        format!("{}..+{} ({} B)", e.lba, sectors, e.bytes)
                    })
                    .collect::<Vec<_>>()
                    .join(", "),
                Some(_) if entry.size > 0 => "embedded".to_owned(),
                Some(_) => "empty".to_owned(),
                None => "none".to_owned(),
            };
            println!("f {:>12}  {full_path}  [{ext_desc}]", entry.size);
        }
    }

    Ok(())
}

fn run() -> Result<()> {
    let mut args = env::args().skip(1);
    let Some(path) = args.next() else {
        eprintln!("Usage: ls <image.iso|/dev/sr0>");
        std::process::exit(2);
    };

    let reader = ImageOrDevice::open(Path::new(&path))?;
    let sectors = reader.sector_count();
    let mut fs = mrr_discfs::open(Box::new(reader))?;

    match fs.udf_revision() {
        Some(rev) => println!(
            "Format: {} {:x}.{:02x}  Label: {:?}  Sectors: {}",
            fs.kind(),
            rev >> 8,
            rev & 0xFF,
            fs.volume_label(),
            sectors
        ),
        None => println!(
            "Format: {}  Label: {:?}  Sectors: {}",
            fs.kind(),
            fs.volume_label(),
            sectors
        ),
    }

    walk(&mut fs, "/", 0)
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}
