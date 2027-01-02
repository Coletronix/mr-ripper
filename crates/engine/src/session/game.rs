//! Ripping a ROM game disc into a playable Windows + Linux bundle.
use super::{Context, Meter, WorkDir, backup, open};
use crate::{game, icon};
use crate::job::Phase;
use crate::naming::{rename_new, unique_folder};
use crate::settings::GameFormat;
use mrr_core::{CancelToken, DiscFs, Error, Event, EventSink, GameInfo, Result, SECTOR, Source};
use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};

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

    // Put together out of sight: the game's folder is there once everything is in it, and never before.
    let work = WorkDir::new(&job.spec.out_dir, job.id)?;
    let made = work.file("game");
    std::fs::create_dir(&made)?;
    let Made { files, icon, not_extracted } = run_inner(context, &made, raw_name, &safe_name, &info, extract_files, from_folder)?;
    job.cancel.check()?;
    let folder = publish(&made, &job.spec.out_dir.join(&safe_name), raw_name, icon.as_deref())?;
    for (name, bytes) in files {
        job.send(Event::FileWritten { path: folder.join(name), bytes });
    }
    match not_extracted {
        Some(error) => Err(Error::Partial(format!("The disc image was made, but its files could not be taken out of it ({error}). It may still run from the image."))),
        None => Ok(()),
    }
}

/// Gives the finished folder its name. The menu entry holds that name, so it is written for each one that is tried.
fn publish(made: &Path, wanted: &Path, title: &str, icon: Option<&str>) -> Result<PathBuf> {
    for _ in 0..1000 {
        let folder = unique_folder(wanted);
        // A menu entry is not opened from where the rip was started.
        game::write_desktop(made, &std::path::absolute(&folder)?, title, icon)?;
        match rename_new(made, &folder) {
            Ok(()) => {
                folder.parent().into_iter().for_each(game::sync_dir);
                return Ok(folder);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
    Err(Error::other(format!("there is no free name for {}", wanted.display())))
}

/// What was put together, and what went wrong without costing the whole rip.
struct Made {
    files: Vec<(String, u64)>,
    icon: Option<String>,
    not_extracted: Option<Error>,
}

fn run_inner(
    context: &Context<'_>,
    out_dir: &Path,
    raw_name: &str,
    safe_name: &str,
    info: &GameInfo,
    extract_files: bool,
    from_folder: bool,
) -> Result<Made> {
    let job = context.job;
    let mut not_extracted = None;
    let mut files = Vec::new();
    let disc = &job.spec.disc;
    let total_weight = 10;
    job.state().steps = (0, total_weight);

    let reader = context.reader();
    let slot = reader.acquire(&job.cancel)?;
    job.set_phase(Phase::Reading);
    context.same_disc()?;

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
        let mut source = open::sectors(context.source())?;
        let expected_bytes = source.sector_count().saturating_mul(SECTOR as u64);
        if expected_bytes == 0 {
            return Err(Error::other("disc reported 0 readable sectors; cannot create an ISO image"));
        }
        let iso_name = format!("{safe_name}.iso");
        let final_iso = out_dir.join(&iso_name);
        let mut out = BufWriter::with_capacity(1 << 20, File::create(&final_iso)?);
        let bad = backup::image(&mut *source, &mut out, job, &job.cancel)?;
        out.into_inner().map_err(|e| Error::Io(e.into_error()))?.sync_all()?;
        if !bad.is_empty() {
            job.warn(&format!("{} sectors could not be read and are blank in the copy; copy protection does this on purpose", bad.len()));
            let list = out_dir.join(game::BAD_SECTORS_FILE);
            let text = game::sector_ranges(&bad);
            std::fs::write(&list, &text)?;
            files.push((game::BAD_SECTORS_FILE.to_owned(), text.len() as u64));
        }
        let bytes = std::fs::metadata(&final_iso)?.len();
        if bytes != expected_bytes {
            return Err(Error::other(format!(
                "incomplete ISO image: wrote {bytes} bytes, expected {expected_bytes} bytes"
            )));
        }
        if let Some(damaged) = open::files(&Source::Iso(final_iso.clone())).ok().and_then(|mut fs| damaged_files(&mut *fs, &bad, &job.cancel)) {
            job.warn(&format!("These files of the disc have unreadable places: {}", shorten(&damaged)));
            let text = damaged.join("\n") + "\n";
            std::fs::write(out_dir.join(game::DAMAGED_FILES_FILE), &text)?;
            files.push((game::DAMAGED_FILES_FILE.to_owned(), text.len() as u64));
        }
        files.push((iso_name.clone(), bytes));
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
                    not_extracted = Some(error);
                }
            }
            job.step_done(3, true);
        }
    }

    job.begin_step(1);
    job.send(Event::Step { name: "Creating Windows and Linux launchers".into() });

    let icon_file = extract_icon(out_dir, iso_path.as_deref(), has_disc_dir, info, context, &job.cancel);
    if let Some(ref icon_name) = icon_file
        && let Ok(meta) = std::fs::metadata(out_dir.join(icon_name))
    {
        files.push((icon_name.clone(), meta.len()));
    }

    if info.has_audio_tracks {
        job.warn("This disc also has CD audio tracks; in-game CD music may need a BIN/CUE image.");
    }

    let written = game::write_bundle(out_dir, raw_name, info, iso_filename.as_deref(), has_disc_dir, icon_file.as_deref())?;
    files.extend(written.into_iter().map(|(path, bytes)| (path.file_name().unwrap_or_default().to_string_lossy().into_owned(), bytes)));
    game::sync_dir(out_dir);
    job.step_done(1, true);
    Ok(Made { files, icon: icon_file, not_extracted })
}

/// The files that lie on sectors which could not be read. An image shows no sign of them, and a game may install for a long
/// while before it comes to one.
fn damaged_files(fs: &mut dyn DiscFs, bad: &[u64], cancel: &CancelToken) -> Option<Vec<String>> {
    if bad.is_empty() {
        return None;
    }
    let mut files = Vec::new();
    collect_files(fs, "", 0, &mut { game::MOST_ENTRIES }, &mut files, &mut 0, cancel).ok()?;
    let is_hit = |extent: &mrr_core::Extent| {
        let end = extent.lba + extent.bytes.div_ceil(SECTOR as u64);
        bad.get(bad.partition_point(|lba| *lba < extent.lba)).is_some_and(|lba| *lba < end)
    };
    files.retain(|(path, _)| fs.extents(path).ok().flatten().is_some_and(|extents| extents.iter().any(is_hit)));
    (!files.is_empty()).then(|| files.into_iter().map(|(path, _)| path).collect())
}

fn shorten(names: &[String]) -> String {
    const MOST: usize = 12;
    let more = if names.len() > MOST { format!(" and {} more", names.len() - MOST) } else { String::new() };
    names[..names.len().min(MOST)].join(", ") + &more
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
    let mut fs: Box<dyn DiscFs> = if has_disc_dir {
        Box::new(mrr_core::FolderFs::new(out_dir.join("disc")))
    } else {
        open::files(&Source::Iso(iso_path?.to_owned())).ok()?
    };
    let Some(ico) = icon::read(&mut *fs, rel, info.icon_index) else {
        context.job.info(&format!("There is no icon in {rel}"));
        return None;
    };
    icon::save(out_dir, &ico, context.tools.ffmpeg.as_ref(), cancel).ok().map(str::to_owned)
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
    collect_files(fs, "", 0, &mut { game::MOST_ENTRIES }, &mut files, &mut total_bytes, cancel)?;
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
    depth: usize,
    left: &mut usize,
    out: &mut Vec<(String, u64)>,
    total_bytes: &mut u64,
    cancel: &CancelToken,
) -> Result<()> {
    cancel.check()?;
    for entry in fs.list(dir)? {
        // A damaged disc can have a folder that holds itself.
        if depth > game::DEEPEST || *left == 0 {
            return Err(Error::malformed("the disc's folders never end"));
        }
        *left -= 1;
        if entry.name.is_empty() || entry.name == "." || entry.name == ".." {
            continue;
        }
        let path = if dir.is_empty() {
            entry.name.clone()
        } else {
            format!("{dir}/{}", entry.name)
        };
        if entry.is_dir {
            collect_files(fs, &path, depth + 1, left, out, total_bytes, cancel)?;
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

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::icon::tests::{bitmap, ico, pe};
    use crate::job::{Job, JobSpec, JobState, Work};
    use crate::queue::Resources;
    use crate::settings::Settings;
    use crate::tools::Tools;
    use mrr_core::{Disc, DiscKind, SectorReader};
    use std::sync::Arc;

    /// An ISO 9660 image. Files are in the top folder or one below it; a file's data begins on the returned sector.
    pub(crate) fn iso(label: &str, files: &[(&str, &[u8])]) -> (Vec<u8>, Vec<u64>) {
        let both = |value: u32| [value.to_le_bytes(), value.to_be_bytes()].concat();
        let record = |lba: u32, size: usize, folder: bool, name: &[u8]| {
            let length = (33 + name.len()).next_multiple_of(2);
            let mut out = vec![length as u8, 0];
            out.extend(both(lba));
            out.extend(both(size as u32));
            out.extend([0; 7]);
            out.extend([if folder { 2 } else { 0 }, 0, 0, 1, 0, 0, 1, name.len() as u8]);
            out.extend(name);
            out.resize(length, 0);
            out
        };
        let mut folders: Vec<&str> = files.iter().filter_map(|(path, _)| path.split_once('/').map(|p| p.0)).collect();
        folders.dedup();
        let first = 19 + folders.len() as u32;
        let (mut at, mut starts) = (first, Vec::new());
        for (_, data) in files {
            starts.push(u64::from(at));
            at += data.len().div_ceil(SECTOR) as u32;
        }
        let listing = |folder: Option<&str>| {
            let mut out = [record(18, SECTOR, true, &[0]), record(18, SECTOR, true, &[1])].concat();
            if folder.is_none() {
                folders.iter().enumerate().for_each(|(n, name)| out.extend(record(19 + n as u32, SECTOR, true, name.as_bytes())));
            }
            for ((path, data), start) in files.iter().zip(&starts) {
                let (parent, name) = path.split_once('/').map_or((None, *path), |(a, b)| (Some(a), b));
                if parent == folder {
                    out.extend(record(*start as u32, data.len(), false, name.as_bytes()));
                }
            }
            out
        };
        let mut volume = vec![0; SECTOR];
        volume[..7].copy_from_slice(b"\x01CD001\x01");
        volume[40..72].fill(b' ');
        volume[40..40 + label.len()].copy_from_slice(label.as_bytes());
        volume[80..88].copy_from_slice(&both(at));
        volume[128..130].copy_from_slice(&2048u16.to_le_bytes());
        let root = record(18, SECTOR, true, &[0]);
        volume[156..156 + root.len()].copy_from_slice(&root);
        let mut image = vec![0; 16 * SECTOR];
        let mut add = |data: &[u8]| {
            image.extend(data);
            image.resize(image.len().next_multiple_of(SECTOR), 0);
        };
        add(&volume);
        add(b"\xFFCD001\x01");
        add(&listing(None));
        folders.iter().for_each(|folder| add(&listing(Some(folder))));
        files.iter().for_each(|(_, data)| add(data));
        (image, starts)
    }

    fn job(source: Source, out_dir: &Path, name: &str) -> Job {
        let mut fs = open::files(&source).unwrap();
        let found = game::detect(&mut *fs, false).unwrap();
        let bytes = 1 << 20;
        let disc = Disc { kind: DiscKind::Game, name: found.title, bytes, game: Some(found.info), ..Default::default() };
        let work = Work::Game { format: GameFormat::PlayableBundle, name: name.into() };
        Job::new(1, JobSpec { source, disc, work, out_dir: out_dir.into(), film: None }, Arc::new(|| {}))
    }

    fn rip(job: &Job) -> Result<()> {
        crate::session::run(job, &Settings::default(), &Tools::default(), &Resources::default())
    }

    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }

    const AUTORUN: &[u8] = b"[autorun]\r\nopen=setup.exe\r\nicon=setup.exe\r\n";

    fn image() -> Vec<u8> {
        let program = pe(&vec![(14, 1, { let mut g = vec![0, 0, 1, 0, 1, 0, 16, 16, 0, 0, 1, 0, 32, 0]; g.extend((bitmap(16, [9; 4]).len() as u32).to_le_bytes()); g.extend([1, 0]); g }), (3, 1, bitmap(16, [9; 4]))], false);
        iso("MY_GAME", &[("AUTORUN.INF", AUTORUN), ("SETUP.EXE", &program), ("DATA/INTRO.BIK", &[7; 5000])]).0
    }

    #[test]
    fn a_game_gets_its_folder_once_it_is_whole() {
        let dir = tempfile::tempdir().unwrap();
        let disc = dir.path().join("disc.iso");
        std::fs::write(&disc, image()).unwrap();
        let out = dir.path().join("games");
        // The same disc twice, and a name that is not for file names.
        for name in ["Dr. Game: 2.0", "Dr. Game: 2.0"] {
            let job = job(Source::Iso(disc.clone()), &out, name);
            rip(&job).unwrap();
            let JobState { files, .. } = job.state().clone();
            assert!(files.iter().all(|(path, _)| path.is_file()) && files.len() > 5, "what is reported is where it says: {files:?}");
        }
        assert_eq!(names(&out), ["Dr. Game - 2.0", "Dr. Game - 2.0 (2)"]);
        for folder in names(&out).iter().map(|name| out.join(name)) {
            assert_eq!(std::fs::read(folder.join("icon.ico")).unwrap(), ico(&[(16, bitmap(16, [9; 4]))]));
            assert_eq!(std::fs::read(folder.join("disc/DATA/INTRO.BIK")).unwrap(), [7; 5000]);
            let entry = std::fs::read_to_string(folder.join("Dr. Game - 2.0.desktop")).unwrap();
            assert!(entry.contains(&format!("Icon={}\n", folder.join("icon.ico").display())), "{entry}");
        }
    }

    #[test]
    fn a_game_that_was_stopped_leaves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let disc = dir.path().join("disc.iso");
        std::fs::write(&disc, image()).unwrap();
        let out = dir.path().join("games");
        let job = job(Source::Iso(disc.clone()), &out, "Game");
        // Gone between the look at it and the rip.
        std::fs::remove_file(&disc).unwrap();
        assert!(rip(&job).is_err());
        assert!(names(&out).is_empty());
        assert!(job.state().files.is_empty());
    }

    #[test]
    fn a_game_from_an_image_that_was_cut_short_is_not_called_done() {
        let dir = tempfile::tempdir().unwrap();
        let (disc, out) = (dir.path().join("disc.iso"), dir.path().join("games"));
        let image = image();
        std::fs::write(&disc, &image[..image.len() - 2 * SECTOR]).unwrap();
        let job = job(Source::Iso(disc), &out, "Game");
        let result = rip(&job);
        assert!(matches!(result, Err(Error::Partial(_))), "{result:?}");
        assert!(out.join("Game/Game.iso").is_file() && !out.join("Game/disc").exists());
    }

    #[test]
    fn files_on_bad_sectors_are_named() {
        let (image, starts) = iso("GAME", &[("A.TXT", &[1; 100]), ("DATA/B.BIN", &[2; 5000]), ("DATA/C.BIN", &[3; 5000])]);
        struct Image(Vec<u8>);
        impl SectorReader for Image {
            fn sector_count(&self) -> u64 {
                (self.0.len() / SECTOR) as u64
            }
            fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
                let from = lba as usize * SECTOR;
                buf.copy_from_slice(self.0.get(from..from + buf.len()).ok_or(Error::NoDisc)?);
                Ok(())
            }
        }
        let mut fs = mrr_discfs::open(Box::new(Image(image))).unwrap();
        let mut hit = |bad: &[u64]| damaged_files(&mut fs, bad, &CancelToken::new()).unwrap_or_default();
        assert_eq!(hit(&[starts[1] + 2, starts[2]]), ["DATA/B.BIN", "DATA/C.BIN"]);
        assert!(hit(&[3, starts[2] + 3]).is_empty(), "before the first file and after the last");
    }

    #[test]
    fn a_folder_that_holds_itself_comes_to_an_end() {
        let (mut image, _) = iso("GAME", &[("LOOP/A.TXT", &[1; 100]), ("RING/A.TXT", &[1; 100])]);
        // The entries of both folders in the top folder lead back to the top folder.
        for (folder, length) in [(0, 38), (1, 38)] {
            let at = 18 * SECTOR + 2 * 34 + folder * length + 2;
            assert_eq!(usize::from(image[at]), 19 + folder);
            image[at] = 18;
        }
        let dir = tempfile::tempdir().unwrap();
        let disc = dir.path().join("loop.iso");
        std::fs::write(&disc, image).unwrap();
        let mut fs = open::files(&Source::Iso(disc)).unwrap();
        assert!(game::detect(&mut *fs, false).is_none());
        let result = extract_disc_fs(&mut *fs, &dir.path().join("out"), 0, &mrr_core::NullSink, &CancelToken::new());
        assert!(matches!(result, Err(Error::Malformed(_))), "{result:?}");
    }
}
