//! Copies of whole discs that lie in folders, ready to be ripped from without the disc.
use crate::titles::clean_label;
use mrr_core::{DiscFs, DiscKind, FileSectorReader, FolderFs, Source};
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Debug, PartialEq)]
pub struct Backup {
    /// An image file, or the folder that holds BDMV or VIDEO_TS.
    pub path: PathBuf,
    pub name: String,
    /// Empty when the file name does not tell.
    pub year: String,
    pub kind: DiscKind,
    pub bytes: u64,
    pub made: Option<SystemTime>,
}

impl Backup {
    pub fn source(&self) -> Source {
        if self.path.is_dir() { Source::Folder(self.path.clone()) } else { Source::Iso(self.path.clone()) }
    }
}

/// "Some Film (2018)" as its name and year.
pub fn split_year(text: &str) -> (String, String) {
    let text = text.trim();
    if let Some((name, year)) = text.strip_suffix(')').and_then(|t| t.rsplit_once('('))
        && year.len() == 4
        && year.bytes().all(|b| b.is_ascii_digit())
        && !name.trim().is_empty()
    {
        return (name.trim().to_owned(), year.to_owned());
    }
    (text.to_owned(), String::new())
}

/// The name to show for a file name: MakeMKV names a backup by the disc's label ("SOME_FILM_D1").
fn title(stem: &str) -> (String, String) {
    let label = stem.contains('_') || !stem.chars().any(char::is_lowercase);
    let (name, year) = split_year(stem);
    (if label { clean_label(&name) } else { name }, year)
}

fn kind(fs: &mut dyn DiscFs) -> Option<DiscKind> {
    if fs.exists("BDMV/index.bdmv") || fs.exists("BDMV/PLAYLIST") {
        // "INDX0300" and later is Ultra HD.
        let uhd = fs.read("BDMV/index.bdmv").is_ok_and(|index| index.get(4..6).is_some_and(|version| version >= &b"03"[..]));
        return Some(if uhd { DiscKind::UltraHd } else { DiscKind::BluRay });
    }
    fs.exists("VIDEO_TS/VIDEO_TS.IFO").then_some(DiscKind::Dvd)
}

/// The size of the films in it, which is nearly all of it. Counting every file takes long on a network drive.
fn films_size(path: &Path) -> u64 {
    ["BDMV/STREAM", "BDMV/STREAM/SSIF", "VIDEO_TS"]
        .iter()
        .filter_map(|folder| std::fs::read_dir(path.join(folder)).ok())
        .flat_map(|entries| entries.flatten())
        .filter_map(|entry| entry.metadata().ok())
        .filter(Metadata::is_file)
        .map(|meta| meta.len())
        .sum()
}

/// What a path is a copy of, if it is one.
pub fn look(path: &Path) -> Option<Backup> {
    let meta = std::fs::metadata(path).ok()?;
    let (stem, kind, bytes) = if meta.is_dir() {
        let kind = kind(&mut FolderFs::new(path))?;
        (path.file_name()?, kind, films_size(path))
    } else {
        let image = path.extension().is_some_and(|e| ["iso", "img", "udf"].iter().any(|known| e.eq_ignore_ascii_case(known)));
        if !image {
            return None;
        }
        let disc_kind = if let Ok(mut fs) = mrr_discfs::open(Box::new(FileSectorReader::open(path).ok()?)) {
            kind(&mut fs).unwrap_or(DiscKind::Data)
        } else {
            // No filesystem this can read: a Nintendo disc, or a raw copy of some other disc, which is still a copy.
            use std::io::Read;
            let mut header = [0u8; 0x60];
            let nintendo = std::fs::File::open(path).ok()?.read_exact(&mut header).is_ok() && crate::game::detect_nintendo(&header).is_some();
            // Whole 2048-byte sectors, and more than the 16 an image starts with: a stray file named .iso is no copy.
            let whole_disc = meta.len() > 16 * mrr_core::SECTOR as u64 && meta.len() % mrr_core::SECTOR as u64 == 0;
            match (nintendo, whole_disc) {
                (true, _) => DiscKind::Game,
                (false, true) => DiscKind::Data,
                (false, false) => return None,
            }
        };
        (path.file_stem()?, disc_kind, meta.len())
    };
    let (name, year) = title(&stem.to_string_lossy());
    Some(Backup { path: path.to_owned(), name, year, kind, bytes, made: meta.modified().ok() })
}

/// The backups directly inside a folder, or the folder itself when it is one. An error when it cannot be opened.
pub fn find(folder: &Path) -> std::io::Result<Vec<Backup>> {
    let entries = std::fs::read_dir(folder)?;
    if let Some(itself) = look(folder) {
        return Ok(vec![itself]);
    }
    let hidden = |path: &Path| path.file_name().is_none_or(|name| name.to_string_lossy().starts_with('.'));
    let mut found: Vec<Backup> = entries.flatten().map(|entry| entry.path()).filter(|path| !hidden(path)).filter_map(|path| look(&path)).collect();
    found.sort_by_key(|backup| backup.name.to_lowercase());
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_files() {
        let pair = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        assert_eq!(title("Some Film (2018)"), pair("Some Film", "2018"));
        assert_eq!(title("GOLDEN_THING_D1"), pair("Golden Thing", ""));
        assert_eq!(title("Film (Director)"), pair("Film (Director)", ""));
        assert_eq!(split_year("(2018)"), pair("(2018)", ""));
    }

    #[test]
    fn finds_copies_and_nothing_else() {
        let dir = std::env::temp_dir().join(format!("mrr-backups-{}", std::process::id()));
        for folder in ["DISC_ONE/BDMV/STREAM", "DISC_FOUR_K/BDMV", "A Film (1999)/VIDEO_TS", ".mr-ripper-1-1/VIDEO_TS", "Holiday"] {
            std::fs::create_dir_all(dir.join(folder)).unwrap();
        }
        let write = |file: &str, data: &[u8]| std::fs::write(dir.join(file), data).unwrap();
        write("DISC_ONE/BDMV/index.bdmv", b"INDX0200");
        write("DISC_ONE/BDMV/STREAM/00001.m2ts", &[0; 500]);
        write("DISC_FOUR_K/BDMV/index.bdmv", b"INDX0300");
        write("A Film (1999)/VIDEO_TS/VIDEO_TS.IFO", b"DVDVIDEO-VMG");
        write(".mr-ripper-1-1/VIDEO_TS/VIDEO_TS.IFO", b"DVDVIDEO-VMG");
        write("not a disc.iso", b"nothing");
        write("Raw Disc.iso", &vec![0; 32 * mrr_core::SECTOR]);
        write("notes.txt", b"text");
        let found = find(&dir).unwrap();
        let short: Vec<_> = found.iter().map(|b| (b.name.as_str(), b.year.as_str(), b.kind)).collect();
        assert_eq!(short, [
                ("A Film", "1999", DiscKind::Dvd),
                ("Four K", "", DiscKind::UltraHd),
                ("One", "", DiscKind::BluRay),
                ("Raw Disc", "", DiscKind::Data),
            ].map(|x| x), "{found:?}");
        assert_eq!(found[2].bytes, 500);
        assert_eq!(find(&dir.join("DISC_ONE")).unwrap().len(), 1, "a folder that is a copy itself");
        assert!(find(&dir.join("missing")).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
