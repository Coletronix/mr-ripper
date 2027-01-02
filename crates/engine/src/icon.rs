//! Icons out of Windows files. A disc's `autorun.inf` may name an `.ico` file, but just as well the game's own program or
//! a library, with the icon inside. All of this comes from a disc, so nothing in it is believed without a look.
use crate::naming::unique_path;
use crate::tools::{Tool, run_capture};
use mrr_core::{CancelToken, DiscFs, FolderFs, Result};
use std::ffi::OsString;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The largest program that is read for its icon. Installers of whole games come as a single one.
const LARGEST: u64 = 256 << 20;

/// Resource types, as Windows numbers them.
const RT_ICON: u32 = 3;
const RT_GROUP_ICON: u32 = 14;
/// More entries than any real program has in one place; a damaged file can claim billions.
const MOST_ENTRIES: usize = 4096;
/// The same for the pictures of one icon.
const MOST_PICTURES: usize = 64;

/// The icon in a file as the contents of an `.ico` file. `index` is the number behind the comma in `autorun.inf`: 0 is the
/// first, and a negative one is a resource's own number. `None` when there is no icon in it.
pub fn extract(data: &[u8], index: i32) -> Option<Vec<u8>> {
    if data.starts_with(b"MZ") {
        let header = usize::try_from(u32_at(data, 0x3C)?).ok()?;
        return match data.get(header..header.checked_add(2)?)? {
            b"PE" if data.get(header..header + 4)? == b"PE\0\0" => from_resources(&Pe::open(data, header)?, index),
            b"NE" => from_resources(&Ne::open(data, header)?, index),
            _ => None,
        };
    }
    clean_ico(data)
}

/// The icon of a file on a disc; see [`extract`].
pub fn read(fs: &mut dyn DiscFs, path: &str, index: i32) -> Option<Vec<u8>> {
    if fs.size(path).ok()? > LARGEST {
        return None;
    }
    extract(&fs.read(path).ok()?, index)
}

/// Saves an icon in a game's folder, as `icon.ico` and, with FFmpeg, as the `icon.png` that Linux desktops show more
/// reliably. Returns the name of the better one. Files of those names are replaced.
pub fn save(folder: &Path, ico: &[u8], ffmpeg: Option<&Tool>, cancel: &CancelToken) -> Result<&'static str> {
    let write = |name: &str, data: &[u8]| {
        let part = folder.join(format!(".{name}.part"));
        let done = File::create(&part)
            .and_then(|mut file| file.write_all(data).and_then(|()| file.sync_all()))
            .and_then(|()| std::fs::rename(&part, folder.join(name)));
        if done.is_err() {
            std::fs::remove_file(&part).ok();
        }
        done
    };
    write("icon.ico", ico)?;
    let Some(ffmpeg) = ffmpeg else { return Ok("icon.ico") };
    let png = folder.join(".icon.part.png");
    let mut args: Vec<OsString> = ["-y", "-v", "error", "-i"].map(OsString::from).to_vec();
    args.push(folder.join("icon.ico").into());
    args.extend(["-frames:v", "1"].map(OsString::from));
    args.push(png.clone().into());
    let made = run_capture(&ffmpeg.path, &ffmpeg.args(&args), cancel, Some(Duration::from_secs(15))).is_ok_and(|o| o.status.success());
    let data = std::fs::read(&png).ok().filter(|data| made && !data.is_empty());
    std::fs::remove_file(&png).ok();
    Ok(if data.is_some_and(|data| write("icon.png", &data).is_ok()) { "icon.png" } else { "icon.ico" })
}

/// A ripped game whose `icon.ico` is a whole program, as older versions saved it when the icon is inside one.
#[derive(Clone, Debug, PartialEq)]
pub struct Broken {
    pub folder: PathBuf,
    /// The icon that belongs there; `None` when the program has none.
    icon: Option<Vec<u8>>,
}

impl Broken {
    pub fn can_be_repaired(&self) -> bool {
        self.icon.is_some()
    }

    /// Puts the icon in place. The file that was there is kept under another name, which is returned.
    pub fn repair(&self, ffmpeg: Option<&Tool>, cancel: &CancelToken) -> Result<PathBuf> {
        let ico = self.icon.as_ref().ok_or_else(|| mrr_core::Error::other("there is no icon in the program"))?;
        let old = self.folder.join("icon.ico");
        let kept = unique_path(&self.folder.join("icon-before-repair.exe"));
        // Copied and not moved, so that there is an icon.ico at every moment.
        std::fs::copy(&old, &kept)?;
        // Windows flushes only what is open for writing.
        File::options().write(true).open(&kept)?.sync_all()?;
        save(&self.folder, ico, ffmpeg, cancel)?;
        Ok(kept)
    }
}

/// Looks for such games in a folder: that of one game, or one that holds many. Changes nothing.
pub fn find_broken(folder: &Path) -> Result<Vec<Broken>> {
    let mut folders = vec![folder.to_owned()];
    folders.extend(std::fs::read_dir(folder)?.flatten().map(|entry| entry.path()).filter(|path| path.is_dir()));
    folders.sort();
    let broken = |folder: PathBuf| {
        let file = folder.join("icon.ico");
        let mut start = [0; 2];
        File::open(&file).ok()?.read_exact(&mut start).ok()?;
        if &start != b"MZ" || !folder.join("game.json").is_file() || file.metadata().ok()?.len() > LARGEST {
            return None;
        }
        let index = crate::game::icon_index(&mut FolderFs::new(folder.join("disc")));
        Some(Broken { icon: extract(&std::fs::read(&file).ok()?, index), folder })
    };
    Ok(folders.into_iter().filter_map(broken).collect())
}

fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(data.get(at..at.checked_add(2)?)?.try_into().ok()?))
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(data.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

/// One picture of an icon: the 8 bytes that describe it (size, colours, planes, depth) and its data.
struct Picture<'a> {
    about: [u8; 8],
    data: &'a [u8],
}

/// A PNG, or a bitmap whose header says so.
fn is_picture(data: &[u8]) -> bool {
    data.starts_with(b"\x89PNG\r\n\x1a\n") || (data.len() > 40 && matches!(u32_at(data, 0), Some(12 | 40 | 108 | 124)))
}

fn write_ico(pictures: &[Picture<'_>]) -> Option<Vec<u8>> {
    if pictures.is_empty() {
        return None;
    }
    let mut out = vec![0, 0, 1, 0];
    out.extend(u16::try_from(pictures.len()).ok()?.to_le_bytes());
    let mut offset = 6 + 16 * pictures.len();
    for picture in pictures {
        out.extend(picture.about);
        out.extend(u32::try_from(picture.data.len()).ok()?.to_le_bytes());
        out.extend(u32::try_from(offset).ok()?.to_le_bytes());
        offset += picture.data.len();
    }
    pictures.iter().for_each(|picture| out.extend(picture.data));
    Some(out)
}

/// An `.ico` file with the pictures that are really in it. One without a fault stays as it is.
fn clean_ico(data: &[u8]) -> Option<Vec<u8>> {
    if data.get(..4)? != [0, 0, 1, 0] {
        return None;
    }
    let count = usize::from(u16_at(data, 4)?);
    let pictures: Vec<_> = (0..count.min(MOST_PICTURES))
        .filter_map(|n| {
            let entry = data.get(6 + 16 * n..6 + 16 * (n + 1))?;
            let (size, from) = (u32_at(entry, 8)? as usize, u32_at(entry, 12)? as usize);
            let data = data.get(from..from.checked_add(size)?).filter(|data| is_picture(data))?;
            Some(Picture { about: entry[..8].try_into().ok()?, data })
        })
        .collect();
    if pictures.len() == count && count > 0 { Some(data.to_owned()) } else { write_ico(&pictures) }
}

trait Resources<'a> {
    /// The icons in the order of the file, each with its number if it has one rather than a name.
    fn groups(&self) -> Vec<(Option<u32>, &'a [u8])>;
    fn picture(&self, id: u16) -> Option<&'a [u8]>;
}

fn from_resources<'a>(file: &impl Resources<'a>, index: i32) -> Option<Vec<u8>> {
    let groups = file.groups();
    let wanted = match usize::try_from(index) {
        Ok(nth) => groups.get(nth),
        Err(_) => groups.iter().find(|(id, _)| *id == Some(index.unsigned_abs())),
    };
    // A wrong number is no reason to go without a picture; nor is one icon that is damaged.
    wanted.into_iter().chain(&groups).find_map(|(_, group)| {
        let count = usize::from(u16_at(group, 4)?).min(MOST_PICTURES);
        let pictures: Vec<_> = (0..count)
            .filter_map(|n| {
                let entry = group.get(6 + 14 * n..6 + 14 * (n + 1))?;
                let data = file.picture(u16_at(entry, 12)?)?;
                // 16-bit programs round sizes up; the true one is here.
                let size = u32_at(entry, 8)? as usize;
                let data = data.get(..size).filter(|_| size > 0).unwrap_or(data);
                is_picture(data).then_some(Picture { about: entry[..8].try_into().ok()?, data })
            })
            .collect();
        write_ico(&pictures)
    })
}

/// A 32 or 64-bit Windows file.
struct Pe<'a> {
    data: &'a [u8],
    /// Where each section is once loaded, how much of it there is, and where that lies in the file.
    sections: Vec<(u32, u32, u32)>,
    /// Where the tree of resources begins in the file.
    root: usize,
}

impl<'a> Pe<'a> {
    fn open(data: &'a [u8], header: usize) -> Option<Self> {
        let count = usize::from(u16_at(data, header + 6)?).min(96);
        let optional = header + 24;
        let table = optional + usize::from(u16_at(data, header + 20)?);
        let directories = optional + if u16_at(data, optional)? == 0x20B { 112 } else { 96 };
        let resources = u32_at(data, directories + 2 * 8)?;
        let sections = (0..count)
            .filter_map(|n| {
                let at = table + 40 * n;
                Some((u32_at(data, at + 12)?, u32_at(data, at + 16)?, u32_at(data, at + 20)?))
            })
            .collect();
        let mut pe = Self { data, sections, root: 0 };
        pe.root = pe.place(resources).filter(|_| resources != 0)?;
        Some(pe)
    }

    /// Where something that is loaded at `address` lies in the file.
    fn place(&self, address: u32) -> Option<usize> {
        let &(start, _, file) = self.sections.iter().find(|(start, size, _)| address >= *start && address - start < *size)?;
        usize::try_from(u64::from(address - start) + u64::from(file)).ok()
    }

    /// One level of the tree: each entry's number, unless it has a name, and where it leads.
    fn level(&self, offset: u32) -> Vec<(Option<u32>, u32)> {
        let at = self.root + (offset & 0x7FFF_FFFF) as usize;
        let count = |at| usize::from(u16_at(self.data, at).unwrap_or(0));
        let entries = (count(at + 12) + count(at + 14)).min(MOST_ENTRIES);
        (0..entries)
            .map_while(|n| {
                let name = u32_at(self.data, at + 16 + 8 * n)?;
                Some(((name & 0x8000_0000 == 0).then_some(name), u32_at(self.data, at + 20 + 8 * n)?))
            })
            .collect()
    }

    fn of_type(&self, kind: u32) -> Vec<(Option<u32>, u32)> {
        let types = self.level(0);
        types.iter().find(|(id, to)| *id == Some(kind) && to & 0x8000_0000 != 0).map(|(_, to)| self.level(*to)).unwrap_or_default()
    }

    /// The data of a resource in its first language.
    fn data(&self, to: u32) -> Option<&'a [u8]> {
        let leaf = if to & 0x8000_0000 == 0 { to } else { self.level(to).first()?.1 };
        if leaf & 0x8000_0000 != 0 {
            return None;
        }
        let at = self.root + leaf as usize;
        let (address, size) = (u32_at(self.data, at)?, u32_at(self.data, at + 4)? as usize);
        let from = self.place(address)?;
        self.data.get(from..from.checked_add(size)?)
    }
}

impl<'a> Resources<'a> for Pe<'a> {
    fn groups(&self) -> Vec<(Option<u32>, &'a [u8])> {
        self.of_type(RT_GROUP_ICON).into_iter().filter_map(|(id, to)| Some((id, self.data(to)?))).collect()
    }
    fn picture(&self, id: u16) -> Option<&'a [u8]> {
        self.of_type(RT_ICON).into_iter().find(|(found, _)| *found == Some(id.into())).and_then(|(_, to)| self.data(to))
    }
}

/// A 16-bit Windows file, such as a program for Windows 3.1 or an icon library.
struct Ne<'a> {
    /// Type, number, data.
    resources: Vec<(u32, Option<u32>, &'a [u8])>,
}

impl<'a> Ne<'a> {
    fn open(data: &'a [u8], header: usize) -> Option<Self> {
        let (table, names) = (u16_at(data, header + 0x24)?, u16_at(data, header + 0x26)?);
        if table == names {
            return None;
        }
        let mut at = header + usize::from(table);
        let shift = u32::from(u16_at(data, at)?);
        if shift > 16 {
            return None;
        }
        at += 2;
        let mut resources = Vec::new();
        while let Some(kind) = u16_at(data, at).filter(|kind| *kind != 0) {
            let count = usize::from(u16_at(data, at + 2)?);
            at += 8;
            for _ in 0..count {
                let (Some(from), Some(size), Some(id)) = (u16_at(data, at), u16_at(data, at + 2), u16_at(data, at + 6)) else { break };
                let from = usize::from(from) << shift;
                // The last one may be rounded up past the end of the file.
                let end = (from + (usize::from(size) << shift)).min(data.len());
                if let Some(found) = data.get(from..end)
                    && kind & 0x8000 != 0
                    && resources.len() < MOST_ENTRIES
                {
                    resources.push((u32::from(kind & 0x7FFF), (id & 0x8000 != 0).then_some(u32::from(id & 0x7FFF)), found));
                }
                at += 12;
            }
        }
        Some(Self { resources })
    }
}

impl<'a> Resources<'a> for Ne<'a> {
    fn groups(&self) -> Vec<(Option<u32>, &'a [u8])> {
        self.resources.iter().filter(|(kind, ..)| *kind == RT_GROUP_ICON).map(|(_, id, data)| (*id, *data)).collect()
    }
    fn picture(&self, id: u16) -> Option<&'a [u8]> {
        self.resources.iter().find(|(kind, found, _)| *kind == RT_ICON && *found == Some(id.into())).map(|(.., data)| *data)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A bitmap of one colour the way icons hold it: 32 bits a pixel, and a mask.
    pub(crate) fn bitmap(side: u32, color: [u8; 4]) -> Vec<u8> {
        let mut out = Vec::new();
        for value in [40, side, side * 2] {
            out.extend(u32::to_le_bytes(value));
        }
        out.extend([1, 0, 32, 0]);
        out.extend([0; 24]);
        (0..side * side).for_each(|_| out.extend(color));
        out.resize(out.len() + (side.div_ceil(32) * 4 * side) as usize, 0);
        out
    }

    fn about(side: u32) -> [u8; 8] {
        [side as u8, side as u8, 0, 0, 1, 0, 32, 0]
    }

    pub(crate) fn ico(pictures: &[(u32, Vec<u8>)]) -> Vec<u8> {
        write_ico(&pictures.iter().map(|(side, data)| Picture { about: about(*side), data }).collect::<Vec<_>>()).unwrap()
    }

    fn group(pictures: &[(u32, &[u8], u16)]) -> Vec<u8> {
        let mut out = vec![0, 0, 1, 0, pictures.len() as u8, 0];
        for (side, data, id) in pictures {
            out.extend(about(*side));
            out.extend((data.len() as u32).to_le_bytes());
            out.extend(id.to_le_bytes());
        }
        out
    }

    /// Resources by type and number.
    type List = Vec<(u32, u32, Vec<u8>)>;

    /// Two icons, numbered 7 and 9; the first has two sizes.
    fn two_icons() -> List {
        let (small, large, other) = (bitmap(16, [1; 4]), bitmap(32, [2; 4]), bitmap(16, [3; 4]));
        vec![
            (14, 7, group(&[(16, &small, 1), (32, &large, 2)])),
            (14, 9, group(&[(16, &other, 3)])),
            (3, 1, small),
            (3, 2, large),
            (3, 3, other),
        ]
    }

    /// A Windows program with nothing in it but these resources.
    pub(crate) fn pe(resources: &List, wide: bool) -> Vec<u8> {
        const ADDRESS: u32 = 0x5000;
        const FILE: usize = 0x400;
        let level = |count: usize| {
            let mut out = vec![0; 14];
            out.extend((count as u16).to_le_bytes());
            out
        };
        let mut kinds: Vec<u32> = resources.iter().map(|r| r.0).collect();
        kinds.sort_unstable();
        kinds.dedup();
        // Types, then the numbers of each type, then one language each, then where the data is, then the data.
        let numbers = 16 + 8 * kinds.len();
        let languages = numbers + 16 * kinds.len() + 8 * resources.len();
        let leaves = languages + 24 * resources.len();
        let mut data_at = leaves + 16 * resources.len();
        let (mut types, mut ids, mut langs, mut entries, mut data) = (level(kinds.len()), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut done = 0;
        for kind in kinds {
            types.extend(kind.to_le_bytes());
            types.extend((0x8000_0000 | (numbers + ids.len()) as u32).to_le_bytes());
            let these: Vec<_> = resources.iter().filter(|r| r.0 == kind).collect();
            ids.extend(level(these.len()));
            for (_, id, bytes) in these {
                ids.extend(id.to_le_bytes());
                ids.extend((0x8000_0000 | (languages + 24 * done) as u32).to_le_bytes());
                langs.extend(level(1));
                langs.extend(1033u32.to_le_bytes());
                langs.extend(((leaves + 16 * done) as u32).to_le_bytes());
                entries.extend((ADDRESS + data_at as u32).to_le_bytes());
                entries.extend((bytes.len() as u32).to_le_bytes());
                entries.extend([0; 8]);
                data.extend(bytes);
                data_at += bytes.len();
                done += 1;
            }
        }
        let section = [types, ids, langs, entries, data].concat();
        let mut out = vec![0; FILE];
        let mut put = |at: usize, bytes: &[u8]| out[at..at + bytes.len()].copy_from_slice(bytes);
        put(0, b"MZ");
        put(0x3C, &0x80u32.to_le_bytes());
        put(0x80, b"PE\0\0");
        put(0x86, &1u16.to_le_bytes());
        let (magic, directories) = if wide { (0x20Bu16, 112) } else { (0x10B, 96) };
        put(0x94, &(directories as u16 + 128).to_le_bytes());
        put(0x98, &magic.to_le_bytes());
        put(0x98 + directories + 16, &ADDRESS.to_le_bytes());
        let table = 0x98 + directories + 128;
        put(table, b".rsrc\0\0\0");
        put(table + 12, &ADDRESS.to_le_bytes());
        put(table + 16, &(section.len() as u32).to_le_bytes());
        put(table + 20, &(FILE as u32).to_le_bytes());
        out.extend(section);
        out
    }

    /// The same for 16-bit Windows, where sizes are rounded up to 16 bytes.
    fn ne(resources: &List) -> Vec<u8> {
        const HEADER: usize = 0x80;
        let mut kinds: Vec<u32> = resources.iter().map(|r| r.0).collect();
        kinds.dedup();
        let table_size = 2 + 8 * kinds.len() + 12 * resources.len() + 2;
        let mut data_at = (HEADER + 0x40 + table_size).next_multiple_of(16);
        let (mut table, mut data) = (4u16.to_le_bytes().to_vec(), Vec::new());
        for kind in kinds {
            let these: Vec<_> = resources.iter().filter(|r| r.0 == kind).collect();
            table.extend((0x8000 | kind as u16).to_le_bytes());
            table.extend((these.len() as u16).to_le_bytes());
            table.extend([0; 4]);
            for (_, id, bytes) in these {
                let size = bytes.len().next_multiple_of(16);
                for value in [(data_at / 16) as u16, (size / 16) as u16, 0, 0x8000 | *id as u16, 0, 0] {
                    table.extend(value.to_le_bytes());
                }
                data.extend(bytes);
                data.resize(data.len() + size - bytes.len(), 0xEE);
                data_at += size;
            }
        }
        table.extend([0, 0]);
        let mut out = vec![0; HEADER + 0x40];
        out[..2].copy_from_slice(b"MZ");
        out[0x3C] = HEADER as u8;
        out[HEADER..HEADER + 2].copy_from_slice(b"NE");
        out[HEADER + 0x24] = 0x40;
        out[HEADER + 0x26..HEADER + 0x28].copy_from_slice(&(0x40 + table_size as u16).to_le_bytes());
        out.extend(table);
        out.resize(out.len().next_multiple_of(16), 0);
        out.extend(data);
        out
    }

    #[test]
    fn icons_come_out_of_programs_and_libraries() {
        let first = ico(&[(16, bitmap(16, [1; 4])), (32, bitmap(32, [2; 4]))]);
        let second = ico(&[(16, bitmap(16, [3; 4]))]);
        for file in [pe(&two_icons(), false), pe(&two_icons(), true), ne(&two_icons())] {
            assert!(file.starts_with(b"MZ"));
            assert_eq!(extract(&file, 0).unwrap(), first);
            assert_eq!(extract(&file, 1).unwrap(), second, "the second");
            assert_eq!(extract(&file, -9).unwrap(), second, "by its number");
            assert_eq!(extract(&file, 5).unwrap(), first, "a number that is not there");
        }
    }

    #[test]
    fn an_icon_file_stays_as_it_is() {
        let good = ico(&[(16, bitmap(16, [1; 4])), (32, bitmap(32, [2; 4]))]);
        assert_eq!(extract(&good, 0).unwrap(), good);
        // Cut short: the small picture is still whole.
        let cut = &good[..good.len() - 100];
        assert_eq!(extract(cut, 0).unwrap(), ico(&[(16, bitmap(16, [1; 4]))]));
    }

    #[test]
    fn files_without_an_icon_give_none() {
        let mut dos = vec![0; 200];
        dos[..2].copy_from_slice(b"MZ");
        let no_icon = vec![(16, 1, vec![0; 64])];
        for file in [&b""[..], b"MZ", b"BM not an icon", &[0, 0, 1, 0, 0, 0], &[0, 0, 1, 0, 9, 0], &dos, &pe(&no_icon, false), &ne(&no_icon)] {
            assert_eq!(extract(file, 0), None);
        }
    }

    #[test]
    fn older_rips_are_repaired_only_when_asked() {
        let dir = tempfile::tempdir().unwrap();
        let game = |name: &str, icon: &[u8]| {
            let folder = dir.path().join(name);
            std::fs::create_dir_all(folder.join("disc")).unwrap();
            std::fs::write(folder.join("game.json"), "{}").unwrap();
            std::fs::write(folder.join("disc/AUTORUN.INF"), "[autorun]\nicon=a.exe,1\n").unwrap();
            std::fs::write(folder.join("icon.ico"), icon).unwrap();
            folder
        };
        let program = pe(&two_icons(), false);
        let good = ico(&[(16, bitmap(16, [3; 4]))]);
        let folder = game("Bad", &program);
        game("Good", &good);
        game("Without", &pe(&vec![(16, 1, vec![0; 64])], false));
        let stray = dir.path().join("Not a game");
        std::fs::create_dir(&stray).unwrap();
        std::fs::write(stray.join("icon.ico"), &program).unwrap();

        let found = find_broken(dir.path()).unwrap();
        let names: Vec<_> = found.iter().map(|b| (b.folder.file_name().unwrap().to_str().unwrap(), b.can_be_repaired())).collect();
        assert_eq!(names, [("Bad", true), ("Without", false)]);
        assert_eq!(std::fs::read(folder.join("icon.ico")).unwrap(), program, "looking changes nothing");

        let kept = found[0].repair(None, &CancelToken::new()).unwrap();
        assert_eq!(std::fs::read(kept).unwrap(), program);
        assert_eq!(std::fs::read(folder.join("icon.ico")).unwrap(), good, "the one autorun.inf asks for");
        assert!(found[1].repair(None, &CancelToken::new()).is_err());
        assert_eq!(find_broken(&folder).unwrap(), [], "the folder of one game, which is fine now");
    }

    #[test]
    fn damaged_files_do_no_harm() {
        for file in [pe(&two_icons(), false), pe(&two_icons(), true), ne(&two_icons()), ico(&[(16, bitmap(16, [1; 4]))])] {
            for end in 0..file.len() {
                extract(&file[..end], 0);
            }
            // Every byte of the headers and tables turned into something huge.
            for at in 0..file.len().min(0x700) {
                for value in [0, 0x7F, 0xFF] {
                    let mut damaged = file.clone();
                    damaged[at..(at + 4).min(file.len())].fill(value);
                    extract(&damaged, 0);
                    extract(&damaged, -7);
                }
            }
        }
    }
}
