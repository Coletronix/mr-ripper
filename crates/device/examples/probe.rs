//! Optical drive probe utility.
//!
//! Usage:
//!   cargo run -p mrr-device --example probe
//!   cargo run -p mrr-device --example probe -- /dev/sr0

use mrr_core::{CD_SECTOR, CdDrive, SECTOR, SectorReader};
use mrr_device::{Drive, MediaState, list_drives};
use std::env;
use std::time::Instant;

const BENCH_BYTES: usize = 16 * 1024 * 1024;

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();

    println!("Detected optical drives:");
    match list_drives() {
        Ok(drives) if drives.is_empty() => {
            println!("  (none)");
        }
        Ok(drives) => {
            for d in &drives {
                let mut caps = Vec::new();
                if d.reads_cd {
                    caps.push("CD");
                }
                if d.reads_dvd {
                    caps.push("DVD");
                }
                if d.reads_bd {
                    caps.push("BD");
                }
                let caps_str = if caps.is_empty() { "unknown".to_owned() } else { caps.join("/") };
                let mount = d
                    .mount_point
                    .as_ref()
                    .map(|p| format!(" [mounted at {}]", p.display()))
                    .unwrap_or_default();
                println!(
                    "  {}  {} {} (fw {}) [{}]{}",
                    d.path, d.vendor, d.model, d.firmware, caps_str, mount
                );
            }
        }
        Err(e) => {
            eprintln!("Failed to list drives: {e}");
        }
    }

    let Some(path) = args.first() else {
        println!("\nPass a drive path (e.g. /dev/sr0) to inspect media and benchmark reads.");
        return;
    };

    println!("\nProbing {path}...");
    let mut drive = match Drive::open(path) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("Failed to open {path}: {e}");
            std::process::exit(1);
        }
    };

    let info = drive.info().clone();
    println!(
        "Drive: {} {} (fw {}), CD={} DVD={} BD={}",
        info.vendor, info.model, info.firmware, info.reads_cd, info.reads_dvd, info.reads_bd
    );
    if let Some(ref mnt) = info.mount_point {
        println!("Mount point: {}", mnt.display());
    }

    let state = match drive.media_state() {
        Ok(s) => {
            println!("Media state: {s}");
            s
        }
        Err(e) => {
            eprintln!("media_state error: {e}");
            std::process::exit(1);
        }
    };

    let profile = match drive.profile() {
        Ok(p) => {
            println!("Profile: {p} (0x{:04X})", p.code());
            p
        }
        Err(e) => {
            eprintln!("profile error: {e}");
            mrr_device::MediaProfile::None
        }
    };

    if state != MediaState::Ready {
        println!("No ready disc to inspect further.");
        return;
    }

    // Copyright flags.
    match drive.dvd_has_css() {
        Ok(Some(v)) => println!("DVD CSS: {v}"),
        Ok(None) => {}
        Err(e) => println!("DVD CSS check error: {e}"),
    }
    match drive.blu_ray_has_aacs() {
        Ok(Some(v)) => println!("Blu-ray AACS: {v}"),
        Ok(None) => {}
        Err(e) => println!("Blu-ray AACS check error: {e}"),
    }

    if profile.is_cd() {
        probe_cd(&mut drive);
    } else {
        probe_data(&mut drive);
    }
}

fn probe_cd(drive: &mut Drive) {
    println!("C2 error pointers supported: {}", drive.supports_c2());
    match drive.catalog_number() {
        Ok(Some(mcn)) => println!("MCN (barcode): {mcn}"),
        Ok(None) => println!("MCN (barcode): (none)"),
        Err(e) => println!("MCN error: {e}"),
    }
    match drive.cd_text() {
        Ok(Some(bytes)) => println!("CD-Text: {} bytes ({} packs)", bytes.len(), bytes.len() / 18),
        Ok(None) => println!("CD-Text: (none)"),
        Err(e) => println!("CD-Text error: {e}"),
    }

    match drive.toc() {
        Ok(toc) => {
            println!(
                "TOC: {} track(s), lead-out LBA {}{}",
                toc.entries.len(),
                toc.leadout,
                toc.first_session_leadout
                    .map(|l| format!(", first-session lead-out LBA {l}"))
                    .unwrap_or_default()
            );
            for (i, entry) in toc.entries.iter().enumerate() {
                let next_lba = toc.entries.get(i + 1).map_or(toc.leadout, |n| n.lba);
                let sectors = next_lba.saturating_sub(entry.lba);
                let secs = f64::from(sectors) / 75.0;
                let kind = if entry.is_audio() { "audio" } else { "data" };
                println!(
                    "  Track {:02}: {:5}  start={:>7}  len={:>7} ({:02}:{:05.2})  ctrl=0x{:X}",
                    entry.number,
                    kind,
                    entry.lba,
                    sectors,
                    (secs as u64) / 60,
                    secs % 60.0,
                    entry.control
                );
            }
            if let Some(first_audio) = toc.entries.iter().find(|e| e.is_audio()) {
                if let Ok(Some(isrc)) = drive.isrc(first_audio.number) {
                    println!("Track {:02} ISRC: {isrc}", first_audio.number);
                }
                let max_sectors = (BENCH_BYTES / CD_SECTOR) as u32;
                let avail = toc.leadout.saturating_sub(first_audio.lba);
                let to_read = max_sectors.min(avail);
                if to_read > 0 {
                    println!(
                        "\nBenchmarking sequential CD-DA read ({} sectors, {:.2} MiB)...",
                        to_read,
                        (to_read as f64 * CD_SECTOR as f64) / (1024.0 * 1024.0)
                    );
                    let start = Instant::now();
                    let mut done = 0u32;
                    let mut cur = first_audio.lba as i32;
                    while done < to_read {
                        let chunk = (to_read - done).min(26);
                        if let Err(e) = drive.read_audio(cur, chunk, false) {
                            eprintln!("CD-DA read failed at LBA {cur}: {e}");
                            return;
                        }
                        done += chunk;
                        cur += chunk as i32;
                    }
                    let elapsed = start.elapsed();
                    let bytes = (to_read as f64) * (CD_SECTOR as f64);
                    let mib_s = bytes / (1024.0 * 1024.0) / elapsed.as_secs_f64().max(1e-9);
                    println!("Read {:.2} MiB in {:.2?} ({:.2} MiB/s)", bytes / (1024.0 * 1024.0), elapsed, mib_s);
                }
            }
        }
        Err(e) => println!("TOC error: {e}"),
    }
}

fn probe_data(drive: &mut Drive) {
    let sectors = drive.sector_count();
    let total_bytes = sectors * (SECTOR as u64);
    println!(
        "Capacity: {} sectors ({:.2} MiB / {:.2} GiB)",
        sectors,
        total_bytes as f64 / (1024.0 * 1024.0),
        total_bytes as f64 / (1024.0 * 1024.0 * 1024.0)
    );
    if sectors == 0 {
        return;
    }

    let want_sectors = ((BENCH_BYTES / SECTOR) as u64).min(sectors);
    let want_bytes = (want_sectors as usize) * SECTOR;
    println!(
        "\nBenchmarking sequential read ({} sectors, {:.2} MiB from LBA 0)...",
        want_sectors,
        want_bytes as f64 / (1024.0 * 1024.0)
    );

    let chunk_sectors = 512u64; // 1 MiB per call (drive splits further to transport limit)
    let mut buf = vec![0u8; (chunk_sectors as usize) * SECTOR];
    let start = Instant::now();
    let mut lba = 0u64;
    while lba < want_sectors {
        let n = (want_sectors - lba).min(chunk_sectors);
        let bytes = (n as usize) * SECTOR;
        if let Err(e) = drive.read_sectors(lba, &mut buf[..bytes]) {
            eprintln!("Sequential read stopped at LBA {lba}: {e}");
            return;
        }
        lba += n;
    }
    let elapsed = start.elapsed();
    let mib = want_bytes as f64 / (1024.0 * 1024.0);
    let mib_s = mib / elapsed.as_secs_f64().max(1e-9);
    println!("Read {mib:.2} MiB in {elapsed:.2?} ({mib_s:.2} MiB/s)");
}
