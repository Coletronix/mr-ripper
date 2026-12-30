//! Ripping a ROM game disc into a playable Windows + Linux bundle.
use super::{Context, Meter, WorkDir, backup, open};
use crate::game;
use crate::job::Phase;
use crate::naming::unique_path;
use crate::settings::GameFormat;
use crate::tools::run_capture;
use mrr_core::{CancelToken, DiscFs, Error, Event, EventSink, GameInfo, Result, SECTOR, Source};
use std::ffi::OsString;
use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub fn run(context: &Context<'_>, format: GameFormat, requested_name: &str) -> Result<()> {
    let job = context.job;
    let disc = &job.spec.disc;
    let info = disc
        .game
        .clone()
        .unwrap_or_else(|| GameInfo { volume_label: disc.label.clone(), ..Default::default() });
    let raw_name = if !requested_name.trim().is_empty() {
        requested_name.trim()
    } else if !disc.name.trim().is_empty() {
        disc.name.trim()
    } else {
        "Game"
    };
    let safe_name = game::folder_name(requested_name, &disc.name);
    let from_folder = matches!(context.source(), Source::Folder(_));
    if from_folder && info.platform.is_console() {
        return Err(Error::other(format!(
            "{} discs boot only from a disc image, and a folder of files cannot be made into one. Rip from the disc or an ISO image instead.",
            info.platform.label()
        )));
    }
    // GameCube and Wii discs have no filesystem to extract.
    let extract_files = format == GameFormat::PlayableBundle && !info.platform.is_nintendo();

    let needed = if extract_files && !from_folder { disc.bytes.saturating_mul(2) } else { disc.bytes };
    context.need_space(needed)?;

    let out_dir = unique_path(&job.spec.out_dir.join(&safe_name));
    std::fs::create_dir_all(&out_dir)?;

    let result = run_inner(context, &out_dir, raw_name, &safe_name, &info, extract_files, from_folder);
    if result.is_err() {
        // Remove empty or incomplete output folders on cancel/error so no broken folder is left behind.
        let _ = std::fs::remove_dir_all(&out_dir);
    }
    result
}

fn run_inner(
    context: &Context<'_>,
    out_dir: &Path,
    raw_name: &str,
    safe_name: &str,
    info: &GameInfo,
    extract_files: bool,
    from_folder: bool,
) -> Result<()> {
    let job = context.job;
    let disc = &job.spec.disc;
    let total_weight = 10;
    job.state().steps = (0, total_weight);

    let reader = context.reader();
    let slot = reader.acquire(&job.cancel)?;
    job.set_phase(Phase::Reading);

    let mut iso_filename: Option<String> = None;
    let mut iso_path: Option<PathBuf> = None;
    let mut has_disc_dir = false;

    if from_folder {
        // Folder source: copy disc contents into `disc/`.
        job.begin_step(9);
        job.send(Event::Step { name: "Copying game files".into() });
        let mut fs = open::files(context.source())?;
        let disc_dir = out_dir.join("disc");
        extract_disc_fs(&mut *fs, &disc_dir, disc.bytes, job, &job.cancel)?;
        has_disc_dir = true;
        job.step_done(9, true);
        drop(fs);
        context.release(slot);
    } else {
        // Drive or ISO source: copy every sector to `<Name>.iso`.
        let iso_weight = if extract_files { 6 } else { 9 };
        job.begin_step(iso_weight);
        job.send(Event::Step { name: "Copying the game disc to ISO".into() });
        let work = WorkDir::new(out_dir, job.id)?;
        let part = work.file("disc.iso");
        let mut source = open::sectors(context.source())?;
        let expected_bytes = source.sector_count().saturating_mul(SECTOR as u64);
        if expected_bytes == 0 {
            return Err(Error::other("disc reported 0 readable sectors; cannot create an ISO image"));
        }
        let mut out = BufWriter::with_capacity(1 << 20, File::create(&part)?);
        let bad = backup::image(&mut *source, &mut out, job, &job.cancel)?;
        out.into_inner().map_err(|e| Error::Io(e.into_error()))?.sync_all()?;
        if !bad.is_empty() {
            job.warn(&format!("{} sectors could not be read and are blank in the copy; copy protection does this on purpose", bad.len()));
            let list = out_dir.join(game::BAD_SECTORS_FILE);
            let text = game::sector_ranges(&bad);
            std::fs::write(&list, &text)?;
            job.send(Event::FileWritten { path: list, bytes: text.len() as u64 });
        }
        let iso_name = format!("{safe_name}.iso");
        let final_iso = out_dir.join(&iso_name);
        std::fs::rename(&part, &final_iso)?;
        let bytes = std::fs::metadata(&final_iso)?.len();
        if bytes != expected_bytes {
            return Err(Error::other(format!(
                "incomplete ISO image: wrote {bytes} bytes, expected {expected_bytes} bytes"
            )));
        }
        game::sync_dir(out_dir);
        job.send(Event::FileWritten { path: final_iso.clone(), bytes });
        iso_filename = Some(iso_name);
        iso_path = Some(final_iso);
        job.step_done(iso_weight, true);
        drop(source);
        // The optical drive is free now; extraction reads from the local ISO on disk.
        context.release(slot);

        if extract_files
            && let Some(iso) = &iso_path
        {
            job.begin_step(3);
            job.send(Event::Step { name: "Extracting files for Linux & Windows".into() });
            let disc_dir = out_dir.join("disc");
            // The ISO is complete by now, so a file that will not extract must not cost the
            // whole rip: the launchers fall back to mounting the ISO.
            match open::files(&Source::Iso(iso.clone())).and_then(|mut fs| extract_disc_fs(&mut *fs, &disc_dir, bytes, job, &job.cancel)) {
                Ok(()) => has_disc_dir = true,
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(error) => {
                    let _ = std::fs::remove_dir_all(&disc_dir);
                    job.warn(&format!("Could not extract files from the ISO ({error}); launchers will mount the ISO directly"));
                }
            }
            job.step_done(3, true);
        }
    }

    job.begin_step(1);
    job.send(Event::Step { name: "Creating Windows and Linux launchers".into() });

    let icon_file = extract_icon(out_dir, iso_path.as_deref(), has_disc_dir, info, context, &job.cancel);
    if let Some(ref icon_name) = icon_file {
        let path = out_dir.join(icon_name);
        if let Ok(meta) = std::fs::metadata(&path) {
            job.send(Event::FileWritten { path, bytes: meta.len() });
        }
    }

    if info.has_audio_tracks {
        job.warn("This disc also has CD audio tracks; in-game CD music may need a BIN/CUE image.");
    }

    let written = game::write_bundle(out_dir, raw_name, info, iso_filename.as_deref(), has_disc_dir, icon_file.as_deref())?;
    for (path, bytes) in written {
        job.send(Event::FileWritten { path, bytes });
    }
    game::sync_dir(out_dir);
    job.step_done(1, true);
    Ok(())
}

fn extract_icon(
    out_dir: &Path,
    iso_path: Option<&Path>,
    has_disc_dir: bool,
    info: &GameInfo,
    context: &Context<'_>,
    cancel: &CancelToken,
) -> Option<String> {
    let rel = info.icon.as_deref()?;
    let ico_bytes = if has_disc_dir {
        let mut fs = mrr_core::FolderFs::new(out_dir.join("disc"));
        fs.read(rel).ok()?
    } else {
        let mut fs = open::files(&Source::Iso(iso_path?.to_owned())).ok()?;
        fs.read(rel).ok()?
    };
    let ico_path = out_dir.join("icon.ico");
    let mut ico_file = File::create(&ico_path).ok()?;
    ico_file.write_all(&ico_bytes).ok()?;
    ico_file.sync_all().ok()?;
    // Convert .ico to .png via ffmpeg when available so Linux desktop environments display it reliably.
    if let Some(ffmpeg) = &context.tools.ffmpeg {
        let png_path = out_dir.join("icon.png");
        let args = ffmpeg.args(&[
            OsString::from("-y"),
            OsString::from("-v"),
            OsString::from("error"),
            OsString::from("-i"),
            ico_path.as_os_str().to_owned(),
            OsString::from("-frames:v"),
            OsString::from("1"),
            png_path.as_os_str().to_owned(),
        ]);
        if run_capture(&ffmpeg.path, &args, cancel, Some(Duration::from_secs(15))).is_ok_and(|o| o.status.success())
            && png_path.is_file()
        {
            if let Ok(png_file) = File::open(&png_path) {
                let _ = png_file.sync_all();
            }
            return Some("icon.png".into());
        }
    }
    Some("icon.ico".into())
}

fn extract_disc_fs(
    fs: &mut dyn DiscFs,
    dest: &Path,
    hint_bytes: u64,
    sink: &dyn EventSink,
    cancel: &CancelToken,
) -> Result<()> {
    std::fs::create_dir_all(dest)?;
    let mut files = Vec::new();
    let mut total_bytes = 0u64;
    collect_files(fs, "", &mut files, &mut total_bytes, cancel)?;
    let total = total_bytes.max(hint_bytes).max(1);
    let mut copied = 0u64;
    let mut meter = Meter::new();
    let mut buf = vec![0u8; 256 * 1024];

    let mut dirs_to_sync = std::collections::BTreeSet::new();
    dirs_to_sync.insert(dest.to_path_buf());
    for (rel_path, expected_size) in files {
        cancel.check()?;
        let out_path = safe_join(dest, &rel_path)?;
        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent)?;
            dirs_to_sync.insert(parent.to_path_buf());
        }
        let mut src = fs.open(&rel_path)?;
        let mut dst = File::create(&out_path)?;
        let mut file_copied = 0u64;
        loop {
            cancel.check()?;
            let n = src.read(&mut buf)?;
            if n == 0 {
                break;
            }
            dst.write_all(&buf[..n])?;
            file_copied += n as u64;
            copied += n as u64;
            if let Some(progress) = meter.tick(copied, total, None) {
                sink.send(Event::Progress(progress));
            }
        }
        dst.sync_all()?;
        if expected_size > 0 && file_copied != expected_size {
            return Err(Error::other(format!(
                "incomplete file extraction for {rel_path}: wrote {file_copied} bytes, expected {expected_size} bytes"
            )));
        }
    }
    for dir in dirs_to_sync {
        game::sync_dir(&dir);
    }
    Ok(())
}

fn collect_files(
    fs: &mut dyn DiscFs,
    dir: &str,
    out: &mut Vec<(String, u64)>,
    total_bytes: &mut u64,
    cancel: &CancelToken,
) -> Result<()> {
    cancel.check()?;
    for entry in fs.list(dir)? {
        if entry.name.is_empty() || entry.name == "." || entry.name == ".." {
            continue;
        }
        let path = if dir.is_empty() {
            entry.name.clone()
        } else {
            format!("{dir}/{}", entry.name)
        };
        if entry.is_dir {
            collect_files(fs, &path, out, total_bytes, cancel)?;
        } else {
            *total_bytes = total_bytes.saturating_add(entry.size);
            out.push((path, entry.size));
        }
    }
    Ok(())
}

fn safe_join(root: &Path, rel: &str) -> Result<PathBuf> {
    let mut out = root.to_path_buf();
    for part in rel.split(['/', '\\']).filter(|p| !p.is_empty() && *p != ".") {
        if part == ".." {
            return Err(Error::malformed(format!("illegal path in disc image: {rel}")));
        }
        out.push(part);
    }
    Ok(out)
}
