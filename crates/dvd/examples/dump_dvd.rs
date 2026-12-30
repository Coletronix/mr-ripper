//! Scan a DVD folder or ISO 9660 image and optionally copy a title to an `.mpg` file.
//!
//! Usage:
//!   cargo run -p mrr-dvd --example dump_dvd -- <DVD_FOLDER_OR_ISO> [--copy ID OUT.mpg] [--subs BASE]

use mrr_core::{
    CancelToken, DirEntry, DiscFs, Error, Event, Extent, FileSectorReader, FolderFs, ReadSeek,
    Result, SECTOR, SectorReader, StreamKind,
};
use mrr_dvd::{SubtitleSink, VobSubWriter, folder_reader, scan};
use std::fs::File;
use std::io::{BufWriter, Cursor};
use std::path::PathBuf;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        eprintln!("Usage: dump <DVD_FOLDER_OR_ISO> [--copy ID OUT.mpg] [--subs BASE]");
        std::process::exit(2);
    }

    let input = PathBuf::from(&args[0]);
    let mut copy_req: Option<(u32, PathBuf)> = None;
    let mut subs_base: Option<PathBuf> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--copy" if i + 2 < args.len() => {
                let id: u32 = args[i + 1]
                    .parse()
                    .map_err(|_| Error::other("invalid title id for --copy"))?;
                copy_req = Some((id, PathBuf::from(&args[i + 2])));
                i += 3;
            }
            "--subs" if i + 1 < args.len() => {
                subs_base = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            other => {
                return Err(Error::other(format!("unexpected argument: {other}")));
            }
        }
    }

    let (dvd_scan, mut reader): (mrr_dvd::DvdScan, Box<dyn SectorReader>) = if input.is_dir() {
        let mut fs = FolderFs::new(&input);
        let dvd_scan = scan(&mut fs)?;
        let reader = folder_reader(Box::new(fs), &dvd_scan)?;
        (dvd_scan, reader)
    } else {
        let iso_reader = FileSectorReader::open(&input)?;
        let mut fs = MinimalIsoFs::open(iso_reader)?;
        let dvd_scan = scan(&mut fs)?;
        let reader: Box<dyn SectorReader> = Box::new(FileSectorReader::open(&input)?);
        (dvd_scan, reader)
    };

    println!("Found {} title(s):", dvd_scan.titles.len());
    for t in &dvd_scan.titles {
        println!(
            "  Title {:2} ({})  {:02}:{:02}:{:02}  {} ch  {:.1} MiB  angles={}  [{}]",
            t.id,
            t.origin,
            t.duration.as_secs() / 3600,
            (t.duration.as_secs() / 60) % 60,
            t.duration.as_secs() % 60,
            t.chapters.len(),
            t.bytes as f64 / (1024.0 * 1024.0),
            t.angles,
            t.segments,
        );
        for s in &t.streams {
            match s.kind {
                StreamKind::Video => println!(
                    "    #{:2} [0x{:02X}] Video: {} {}x{} {:.2}fps {} {}",
                    s.index, s.id, s.codec, s.width, s.height, s.frame_rate, s.aspect, s.note
                ),
                StreamKind::Audio => println!(
                    "    #{:2} [0x{:02X}] Audio: {} {} {}ch ({}) {}Hz {}",
                    s.index,
                    s.id,
                    s.codec,
                    s.language,
                    s.channels,
                    s.layout,
                    s.sample_rate,
                    s.note
                ),
                StreamKind::Subtitle => println!(
                    "    #{:2} [0x{:02X}] Sub:   {} {} forced={} {}",
                    s.index, s.id, s.codec, s.language, s.forced, s.note
                ),
            }
        }
    }

    if let Some((id, out_path)) = copy_req {
        let file = File::create(&out_path)?;
        let mut out = BufWriter::new(file);
        let mut vobsub = match &subs_base {
            Some(base) => Some(VobSubWriter::from_base(base)?),
            None => None,
        };
        let sink = |ev: Event| match ev {
            Event::Progress(p) => {
                eprint!(
                    "\rCopying title {id}: {:.1}% ({:.1} MiB/s) LBA {:?}   ",
                    p.fraction() * 100.0,
                    p.bytes_per_second / (1024.0 * 1024.0),
                    p.lba
                );
            }
            Event::SectorIssue { lba, count, recovered } => {
                eprintln!("\nSector issue at LBA {lba} (count={count}, recovered={recovered})");
            }
            _ => {}
        };

        let stats = dvd_scan.copy_title(
            id,
            &mut *reader,
            &mut out,
            vobsub.as_mut().map(|w| w as &mut dyn SubtitleSink),
            &sink,
            &CancelToken::new(),
        )?;
        eprintln!();
        println!(
            "Wrote {} bytes ({} sectors read, {} NAV dropped, {} bad, {} recovered, {} without video) to {}",
            stats.bytes_written,
            stats.sectors_read,
            stats.nav_packs_dropped,
            stats.bad_sectors,
            stats.recovered_sectors,
            stats.dropped_sectors,
            out_path.display()
        );
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Minimal ISO 9660 reader for scanning `.iso` images without depending on mrr-discfs
// ---------------------------------------------------------------------------

struct IsoEntry {
    name: String,
    is_dir: bool,
    lba: u64,
    size: u64,
}

struct MinimalIsoFs {
    reader: FileSectorReader,
    label: String,
    root_lba: u64,
    root_size: u64,
}

impl MinimalIsoFs {
    fn open(mut reader: FileSectorReader) -> Result<Self> {
        let mut pvd = [0u8; SECTOR];
        for sec in 16u64..32 {
            reader.read_sectors(sec, &mut pvd)?;
            if pvd[0] == 1 && &pvd[1..6] == b"CD001" {
                let label = String::from_utf8_lossy(&pvd[40..72]).trim().to_owned();
                let root_rec = &pvd[156..190];
                let root_lba = u64::from(u32::from_le_bytes([
                    root_rec[2],
                    root_rec[3],
                    root_rec[4],
                    root_rec[5],
                ]));
                let root_size = u64::from(u32::from_le_bytes([
                    root_rec[10],
                    root_rec[11],
                    root_rec[12],
                    root_rec[13],
                ]));
                return Ok(Self { reader, label, root_lba, root_size });
            }
            if pvd[0] == 255 {
                break;
            }
        }
        Err(Error::malformed("no ISO 9660 primary volume descriptor found"))
    }

    fn read_dir(&mut self, lba: u64, size: u64) -> Result<Vec<IsoEntry>> {
        let sectors = size.div_ceil(SECTOR as u64) as usize;
        let mut buf = vec![0u8; sectors * SECTOR];
        self.reader.read_sectors(lba, &mut buf)?;
        let mut entries = Vec::new();
        let mut off = 0usize;
        let limit = (size as usize).min(buf.len());
        while off < limit {
            let rec_len = usize::from(buf[off]);
            if rec_len == 0 {
                // Skip to next sector boundary.
                off = (off / SECTOR + 1) * SECTOR;
                continue;
            }
            if off + rec_len > limit || rec_len < 34 {
                break;
            }
            let rec = &buf[off..off + rec_len];
            let name_len = usize::from(rec[32]);
            if 33 + name_len <= rec_len {
                let raw_name = &rec[33..33 + name_len];
                if raw_name != [0] && raw_name != [1] {
                    let s = String::from_utf8_lossy(raw_name);
                    let clean = s.split(';').next().unwrap_or("").trim_end_matches('.');
                    let entry_lba =
                        u64::from(u32::from_le_bytes([rec[2], rec[3], rec[4], rec[5]]));
                    let entry_size =
                        u64::from(u32::from_le_bytes([rec[10], rec[11], rec[12], rec[13]]));
                    entries.push(IsoEntry {
                        name: clean.to_owned(),
                        is_dir: (rec[25] & 0x02) != 0,
                        lba: entry_lba,
                        size: entry_size,
                    });
                }
            }
            off += rec_len;
        }
        Ok(entries)
    }

    fn resolve(&mut self, path: &str) -> Result<IsoEntry> {
        let mut cur = IsoEntry {
            name: String::new(),
            is_dir: true,
            lba: self.root_lba,
            size: self.root_size,
        };
        for part in path.split('/').filter(|p| !p.is_empty() && *p != ".") {
            if !cur.is_dir {
                return Err(Error::NotFound(path.to_owned()));
            }
            let children = self.read_dir(cur.lba, cur.size)?;
            cur = children
                .into_iter()
                .find(|e| e.name.eq_ignore_ascii_case(part))
                .ok_or_else(|| Error::NotFound(path.to_owned()))?;
        }
        Ok(cur)
    }
}

impl DiscFs for MinimalIsoFs {
    fn volume_label(&self) -> String {
        self.label.clone()
    }
    fn list(&mut self, dir: &str) -> Result<Vec<DirEntry>> {
        let entry = self.resolve(dir)?;
        if !entry.is_dir {
            return Err(Error::NotFound(dir.to_owned()));
        }
        let items = self.read_dir(entry.lba, entry.size)?;
        Ok(items
            .into_iter()
            .map(|e| DirEntry { name: e.name, is_dir: e.is_dir, size: e.size })
            .collect())
    }
    fn size(&mut self, path: &str) -> Result<u64> {
        let e = self.resolve(path)?;
        if e.is_dir { Err(Error::NotFound(path.to_owned())) } else { Ok(e.size) }
    }
    fn open(&mut self, path: &str) -> Result<Box<dyn ReadSeek>> {
        let e = self.resolve(path)?;
        if e.is_dir {
            return Err(Error::NotFound(path.to_owned()));
        }
        let sectors = e.size.div_ceil(SECTOR as u64) as usize;
        let mut buf = vec![0u8; sectors * SECTOR];
        self.reader.read_sectors(e.lba, &mut buf)?;
        buf.truncate(e.size as usize);
        Ok(Box::new(Cursor::new(buf)))
    }
    fn extents(&mut self, path: &str) -> Result<Option<Vec<Extent>>> {
        let e = self.resolve(path)?;
        if e.is_dir {
            return Err(Error::NotFound(path.to_owned()));
        }
        Ok(Some(vec![Extent { lba: e.lba, bytes: e.size }]))
    }
}
