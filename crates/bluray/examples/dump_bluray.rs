//! Scan a Blu-ray/UHD folder and optionally copy a title to a continuous `.ts` file.
//!
//! Usage:
//!   cargo run -p mrr-bluray --example dump_bluray -- <FOLDER>
//!   cargo run -p mrr-bluray --example dump_bluray -- <FOLDER> --copy <ID> <OUT.ts>

use mrr_bluray::{PlainClips, libbluray_available, open_libbluray, scan};
use mrr_core::{CancelToken, Error, Event, FolderFs, StreamKind};
use std::env;
use std::fs::File;
use std::io::BufWriter;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("error: {msg}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        eprintln!("Usage: dump <BD_FOLDER> [--copy <TITLE_ID> <OUT.ts>]");
        return Ok(());
    }

    let folder = PathBuf::from(&args[0]);
    let mut copy_req: Option<(u32, PathBuf)> = None;
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--copy" {
            let id_str = args
                .get(i + 1)
                .ok_or_else(|| "--copy requires <ID> <OUT.ts>".to_owned())?;
            let out_str = args
                .get(i + 2)
                .ok_or_else(|| "--copy requires <ID> <OUT.ts>".to_owned())?;
            let id = id_str
                .parse::<u32>()
                .map_err(|_| format!("invalid title id: {id_str:?}"))?;
            copy_req = Some((id, PathBuf::from(out_str)));
            i += 3;
        } else {
            return Err(format!("unknown argument: {}", args[i]));
        }
    }

    let mut fs = FolderFs::new(&folder);
    let bd = scan(&mut fs).map_err(|e| e.to_string())?;

    println!(
        "Format: {} | libbluray: {}",
        if bd.uhd { "4K Ultra HD Blu-ray" } else { "Blu-ray" },
        if libbluray_available() { "available" } else { "not found" }
    );
    if let Some(title) = &bd.meta_title {
        println!("Disc title: {title}");
    }
    println!("Titles found: {}", bd.titles.len());
    println!();

    for t in &bd.titles {
        println!(
            "Title {:>5} ({})  {}  {:.1} MiB  {} ch  angles:{}  clips:[{}]",
            t.id,
            t.origin,
            fmt_duration(t.duration),
            t.bytes as f64 / (1024.0 * 1024.0),
            t.chapters.len(),
            t.angles,
            t.segments,
        );
        for s in &t.streams {
            match s.kind {
                StreamKind::Video => {
                    let hdr = if s.hdr.is_empty() { "" } else { s.hdr.as_str() };
                    println!(
                        "    [{}] video  PID 0x{:04x}  {}  {}x{} @{:.3}fps {} {} {}",
                        s.index, s.id, s.codec, s.width, s.height, s.frame_rate, s.aspect, hdr, s.note
                    );
                }
                StreamKind::Audio => {
                    let lang = if s.language.is_empty() { "und" } else { &s.language };
                    println!(
                        "    [{}] audio  PID 0x{:04x}  {}  {}  {} ({}ch) {}Hz {}",
                        s.index, s.id, s.codec, lang, s.layout, s.channels, s.sample_rate, s.note
                    );
                }
                StreamKind::Subtitle => {
                    let lang = if s.language.is_empty() { "und" } else { &s.language };
                    println!(
                        "    [{}] sub    PID 0x{:04x}  {}  {} {}",
                        s.index, s.id, s.codec, lang, s.note
                    );
                }
            }
        }
    }

    if let Some((id, out_path)) = copy_req {
        println!();
        println!("Copying title {id} -> {} ...", out_path.display());
        let cancel = CancelToken::new();
        let sink = |ev: Event| {
            if let Event::Progress(p) = ev {
                let mb = p.done as f64 / (1024.0 * 1024.0);
                let total_mb = p.total as f64 / (1024.0 * 1024.0);
                let rate = p.bytes_per_second / (1024.0 * 1024.0);
                eprint!("\r  {mb:.1} / {total_mb:.1} MiB ({rate:.1} MiB/s)   ");
            }
        };

        let out_file = File::create(&out_path).map_err(|e| e.to_string())?;
        let mut writer = BufWriter::with_capacity(256 * 1024, out_file);
        let mut plain = PlainClips::new(Box::new(FolderFs::new(&folder)));

        let result = bd.copy_title(id, &mut plain, &mut writer, &sink, &cancel);
        let stats = match result {
            Ok(s) => s,
            Err(Error::Protected { .. }) if libbluray_available() => {
                eprintln!("\nEncrypted stream detected; retrying via libbluray...");
                let out_file = File::create(&out_path).map_err(|e| e.to_string())?;
                let mut writer = BufWriter::with_capacity(256 * 1024, out_file);
                let mut lb = open_libbluray(&folder.to_string_lossy()).map_err(|e| e.to_string())?;
                bd.copy_title(id, &mut lb, &mut writer, &sink, &cancel)
                    .map_err(|e| e.to_string())?
            }
            Err(e) => return Err(e.to_string()),
        };

        eprintln!();
        let secs = stats.duration.as_secs_f64().max(1e-6);
        let mbps = (stats.bytes_read as f64 / (1024.0 * 1024.0)) / secs;
        println!(
            "Done: read {} B, wrote {} B ({} packets, {} dropped, {} clips) in {:.2}s ({:.1} MiB/s)",
            stats.bytes_read,
            stats.bytes_written,
            stats.packets_written,
            stats.packets_dropped,
            stats.clips_copied,
            secs,
            mbps
        );
    }

    Ok(())
}

fn fmt_duration(d: Duration) -> String {
    let total = d.as_secs();
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    format!("{h:02}:{m:02}:{s:02}")
}
