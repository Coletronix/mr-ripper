//! The installed themes: the built-in theme files (`crates/app/themes/`, embedded at build time)
//! and the user's own `.json` files in `<config_dir>/themes/`. A theme can be dropped in,
//! edited there and reloaded, or imported from a `.json` file or `.zip` archive (with pictures).

use super::decor::{self, Decor};
use super::file::{self, ThemeFile};
use super::Tokens;
use mrr_engine::settings::config_dir;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// The built-in themes, in menu order: (id, file text).
const BUILTIN: [(&str, &str); 7] = [
    ("dark", include_str!("../../themes/dark.json")),
    ("light", include_str!("../../themes/light.json")),
    ("midnight", include_str!("../../themes/midnight.json")),
    ("vinyl", include_str!("../../themes/vinyl.json")),
    ("fjord", include_str!("../../themes/fjord.json")),
    ("blossom", include_str!("../../themes/blossom.json")),
    ("mr-dvd", include_str!("../../themes/mr-dvd/mr-dvd.json")),
];

type PictureAsset = (&'static str, &'static [u8]);
type BuiltinPictures = (&'static str, &'static [PictureAsset]);

/// Pictures bundled with built-in themes: `(theme_id, &[(relative_path, bytes)])`.
const BUILTIN_PICTURES: &[BuiltinPictures] = &[(
    "mr-dvd",
    &[
        ("pictures/top-bar.svg", include_bytes!("../../themes/mr-dvd/pictures/top-bar.svg")),
        ("pictures/window-edge.svg", include_bytes!("../../themes/mr-dvd/pictures/window-edge.svg")),
        ("pictures/vu-meter.svg", include_bytes!("../../themes/mr-dvd/pictures/vu-meter.svg")),
        ("pictures/red-switch.svg", include_bytes!("../../themes/mr-dvd/pictures/red-switch.svg")),
        ("pictures/crt-bezel.svg", include_bytes!("../../themes/mr-dvd/pictures/crt-bezel.svg")),
        ("pictures/crt-screen.svg", include_bytes!("../../themes/mr-dvd/pictures/crt-screen.svg")),
        ("pictures/crt-card.svg", include_bytes!("../../themes/mr-dvd/pictures/crt-card.svg")),
        ("pictures/button-80s.svg", include_bytes!("../../themes/mr-dvd/pictures/button-80s.svg")),
        ("pictures/sidebar-chassis.svg", include_bytes!("../../themes/mr-dvd/pictures/sidebar-chassis.svg")),
        ("pictures/amber-lamp.svg", include_bytes!("../../themes/mr-dvd/pictures/amber-lamp.svg")),
        ("pictures/bottom-panel.svg", include_bytes!("../../themes/mr-dvd/pictures/bottom-panel.svg")),
        ("pictures/jewel-lights.svg", include_bytes!("../../themes/mr-dvd/pictures/jewel-lights.svg")),
        ("pictures/bottom-switch.svg", include_bytes!("../../themes/mr-dvd/pictures/bottom-switch.svg")),
        ("pictures/disc.svg", include_bytes!("../../themes/mr-dvd/pictures/disc.svg")),
    ],
)];

/// Maps retired theme aliases to their current built-in id.
pub fn canonical(id: &str) -> &str {
    match id {
        "spaceballs" => "mr-dvd",
        other => other,
    }
}

/// The theme used when none is chosen or the chosen one can't be used.
pub const DEFAULT: &str = file::ROOT;
/// Most user themes kept.
const MAX_THEMES: usize = 64;
/// Most files (themes and pictures) read from one zip, and most bytes they unpack to.
const MAX_ENTRIES: usize = 256;
const MAX_ZIP_BYTES: usize = 32 * 1024 * 1024;

fn builtin_files() -> &'static [ThemeFile] {
    static FILES: OnceLock<Vec<ThemeFile>> = OnceLock::new();
    FILES.get_or_init(|| {
        BUILTIN
            .iter()
            .filter_map(|(id, text)| match file::parse(text) {
                Ok(mut f) if f.id == *id => {
                    if let Some((_, pics)) = BUILTIN_PICTURES.iter().find(|(tid, _)| tid == id) {
                        for &(rel, bytes) in *pics {
                            match decor::data_url(rel, bytes) {
                                Ok(url) => {
                                    f.images.insert(rel.to_owned(), url);
                                }
                                Err(e) => log::error!("built-in theme {id} picture {rel}: {e}"),
                            }
                        }
                    }
                    Some(f)
                }
                Ok(f) => {
                    log::error!("built-in theme {id} has the id {}", f.id);
                    None
                }
                Err(e) => {
                    log::error!("built-in theme {id}: {e}");
                    None
                }
            })
            .collect()
    })
}

fn builtin_file(id: &str) -> Option<&'static ThemeFile> {
    builtin_files().iter().find(|f| f.id == id)
}

/// The tokens of a built-in theme.
pub fn builtin(id: &str) -> Option<Tokens> {
    static TOKENS: OnceLock<Vec<(String, Tokens)>> = OnceLock::new();
    TOKENS
        .get_or_init(|| {
            builtin_files()
                .iter()
                .filter_map(|f| match file::resolve(&f.id, &builtin_file) {
                    Ok(t) => Some((f.id.clone(), t)),
                    Err(e) => {
                        log::error!("built-in theme: {e}");
                        None
                    }
                })
                .collect()
        })
        .iter()
        .find(|(i, _)| i == id)
        .map(|(_, t)| *t)
}

/// The default (Dark) theme's tokens.
pub fn default_tokens() -> Tokens {
    builtin(DEFAULT).unwrap_or_default()
}

/// Built-in themes metadata, in order.
#[cfg(test)]
pub fn builtin_list() -> Vec<Listed> {
    builtin_files()
        .iter()
        .map(|f| Listed {
            id: f.id.clone(),
            name: f.name.clone(),
            description: f.description.clone(),
            author: f.author.clone(),
            builtin: true,
        })
        .collect()
}

/// Whether `id` is a built-in theme.
pub fn is_builtin(id: &str) -> bool {
    builtin_file(id).is_some()
}

/// One of the user's themes.
#[derive(Clone)]
struct UserTheme {
    file: ThemeFile,
    /// The file as written, kept so a reimport or export keeps its layout.
    text: String,
    /// File name inside the themes directory (e.g. `my-theme.json`).
    file_name: String,
}

#[derive(Default)]
struct State {
    user: Vec<UserTheme>,
    /// Files that could not be read, described.
    problems: Vec<String>,
    /// Directory where user themes are read/written (`None` when persistence is off, e.g. demo/tests).
    dir: Option<PathBuf>,
    /// Bumped whenever the set of themes changes, so the app restyles.
    generation: u64,
    /// Decoded pictures by theme, for the generation they were made in.
    decor: (u64, HashMap<String, Option<Arc<Decor>>>),
}

fn lock() -> std::sync::MutexGuard<'static, State> {
    static S: OnceLock<Mutex<State>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(State::default())).lock().unwrap_or_else(PoisonError::into_inner)
}

/// Starts the library: with `persist`, reads the user's themes from `<config_dir>/themes/`.
pub fn init(persist: bool) {
    init_in(persist.then(folder));
}

/// Starts the library backed by a specific folder (or in-memory when `None`).
pub fn init_in(dir: Option<PathBuf>) {
    let mut s = lock();
    s.dir = dir;
    s.user.clear();
    s.problems.clear();
    s.generation += 1;
    let should_load = s.dir.is_some();
    drop(s);
    if should_load {
        reload();
    }
}

/// Reads the user's themes folder again (after editing or dropping a file in it).
pub fn reload() {
    let mut s = lock();
    let Some(dir) = s.dir.clone() else { return };
    s.user.clear();
    s.problems.clear();
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("json")))
        .collect();
    paths.sort();
    for path in paths.into_iter().take(MAX_THEMES) {
        let file_name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t.trim_start_matches('\u{feff}').to_string(),
            Err(e) => {
                s.problems.push(format!("{file_name}: {e}"));
                continue;
            }
        };
        match file::parse(&text) {
            Ok(f) if is_builtin(&f.id) => {
                s.problems.push(format!("{file_name}: the id \"{}\" belongs to a built-in theme", f.id));
            }
            Ok(f) if s.user.iter().any(|u| u.file.id == f.id) => {
                s.problems.push(format!("{file_name}: another file already has the id \"{}\"", f.id));
            }
            Ok(file) => s.user.push(UserTheme { file, text, file_name }),
            Err(e) => s.problems.push(format!("{file_name}: {e}")),
        }
    }
    s.generation += 1;
    let state = &mut *s;
    for u in &state.user {
        if let Err(e) = check_in(&state.user, &u.file.id) {
            state.problems.push(e);
        }
    }
}

/// Bumped whenever the installed themes change.
pub fn generation() -> u64 {
    lock().generation
}

/// Files in the themes folder that could not be used, described.
pub fn problems() -> Vec<String> {
    lock().problems.clone()
}

/// A theme as listed in Settings.
#[derive(Debug, Clone, PartialEq)]
pub struct Listed {
    pub id: String,
    pub name: String,
    pub description: String,
    pub author: String,
    pub builtin: bool,
}

/// Every theme: the built-in ones in their order, then the user's sorted by name.
pub fn list() -> Vec<Listed> {
    let s = lock();
    let mut user: Vec<Listed> = s
        .user
        .iter()
        .map(|u| Listed {
            id: u.file.id.clone(),
            name: u.file.name.clone(),
            description: u.file.description.clone(),
            author: u.file.author.clone(),
            builtin: false,
        })
        .collect();
    user.sort_by_key(|l| l.name.to_lowercase());
    builtin_files()
        .iter()
        .map(|f| Listed {
            id: f.id.clone(),
            name: f.name.clone(),
            description: f.description.clone(),
            author: f.author.clone(),
            builtin: true,
        })
        .chain(user)
        .collect()
}

/// The display name of theme `id` (the id itself when not installed).
pub fn name(id: &str) -> String {
    list().into_iter().find(|l| l.id == id).map_or_else(|| id.to_string(), |l| l.name)
}

fn resolve_in(user: &[UserTheme], id: &str) -> Result<Tokens, String> {
    let lookup = |id: &str| builtin_file(id).or_else(|| user.iter().find(|u| u.file.id == id).map(|u| &u.file));
    file::resolve(id, &lookup)
}

fn decor_in(user: &[UserTheme], id: &str) -> Result<Option<Decor>, String> {
    let lookup = |id: &str| builtin_file(id).or_else(|| user.iter().find(|u| u.file.id == id).map(|u| &u.file));
    let chain = file::chain(id, &lookup)?;
    decor::resolve(&file::merge(&chain)).map_err(|e| format!("Theme \"{}\": {e}", chain[0].name))
}

fn check_in(user: &[UserTheme], id: &str) -> Result<(), String> {
    resolve_in(user, id)?;
    decor_in(user, id).map(|_| ())
}

/// The tokens of theme `id`.
pub fn tokens(id: &str) -> Result<Tokens, String> {
    if let Some(t) = builtin(id) {
        return Ok(t);
    }
    resolve_in(&lock().user, id)
}

/// The pictures of theme `id` and where they go (`None` for a theme without `decor`).
pub fn decor(id: &str) -> Result<Option<Arc<Decor>>, String> {
    let mut s = lock();
    if s.decor.0 != s.generation {
        s.decor = (s.generation, HashMap::new());
    }
    if let Some(d) = s.decor.1.get(id) {
        return Ok(d.clone());
    }
    let d = decor_in(&s.user, id)?.map(Arc::new);
    s.decor.1.insert(id.to_string(), d.clone());
    Ok(d)
}

/// `path` relative to the folder of `base` (both zip entry names), with `.` and `..` resolved;
/// `None` when it climbs out of the zip.
fn zip_path(base: &str, path: &str) -> Option<String> {
    let dir = base.rsplit_once('/').map_or("", |(d, _)| d);
    let mut parts: Vec<&str> = Vec::new();
    for part in dir.split('/').chain(path.split('/')) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p),
        }
    }
    Some(parts.join("/"))
}

/// Embeds pictures referenced by `f.decor` from `pictures` into `f.images` as `data:` URLs,
/// so the installed theme file stands alone.
fn embed(name: &str, f: &mut ThemeFile, pictures: &[(String, Vec<u8>)]) -> Result<Option<String>, String> {
    let mut added = false;
    for wanted in decor::references(&f.decor) {
        if f.images.contains_key(&wanted) {
            continue;
        }
        let found = [zip_path(name, &wanted), zip_path("", &wanted)]
            .into_iter()
            .flatten()
            .find_map(|p| pictures.iter().find(|(n, _)| *n == p));
        if let Some((n, bytes)) = found {
            f.images.insert(wanted, decor::data_url(n, bytes).map_err(|e| format!("{name}: {e}"))?);
            added = true;
        }
    }
    Ok(added.then(|| file::to_text(f)))
}

/// Imports a theme file (`.json`) or archive (`.zip`) from disk. When importing an unzipped
/// `.json` file, any pictures referenced by relative paths beside it are embedded into `images`
/// as `data:` URLs (paths that climb above the theme file's folder are ignored).
pub fn import_file(path: &Path) -> Result<Vec<String>, String> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
    let bytes = std::fs::read(path).map_err(|e| format!("Could not read {name}: {e}"))?;
    if !bytes.starts_with(b"PK")
        && let Some(dir) = path.parent()
        && let Ok(text) = std::str::from_utf8(&bytes)
        && let Ok(mut f) = file::parse(text.trim_start_matches('\u{feff}'))
    {
        let mut pictures = Vec::new();
        for wanted in decor::references(&f.decor) {
            if f.images.contains_key(&wanted) || wanted.starts_with('/') || wanted.starts_with('\\') {
                continue;
            }
            if let Some(rel) = zip_path("", &wanted)
                && decor::is_picture(&rel)
                && let Ok(pic_bytes) = std::fs::read(dir.join(&rel))
            {
                pictures.push((rel, pic_bytes));
            }
        }
        if let Some(updated) = embed("", &mut f, &pictures)? {
            return import(&name, updated.as_bytes());
        }
    }
    import(&name, &bytes)
}

/// Adds the themes in `bytes` (a `.json` theme file, or a `.zip` of them and the pictures they
/// use) and persists them if persistence is enabled. Returns the added ids, first the one to switch to.
pub fn import(name: &str, bytes: &[u8]) -> Result<Vec<String>, String> {
    type Named<T> = Vec<(String, T)>;
    let (texts, pictures): (Named<String>, Named<Vec<u8>>) = if bytes.starts_with(b"PK") {
        let (entries, pictures): (Vec<_>, Vec<_>) = unzip(bytes)?
            .into_iter()
            .filter(|(n, _)| !n.starts_with("__MACOSX/"))
            .partition(|(n, _)| n.to_lowercase().ends_with(".json"));
        let themes: Vec<(String, String)> = entries
            .into_iter()
            .map(|(n, b)| String::from_utf8(b).map(|t| (n.clone(), t)).map_err(|_| format!("{n} is not text")))
            .collect::<Result<_, _>>()?;
        if themes.is_empty() {
            return Err(format!("{name} holds no theme files (.json)."));
        }
        (themes, pictures)
    } else {
        let text = String::from_utf8(bytes.to_vec()).map_err(|_| format!("{name} is not a theme file."))?;
        (vec![(name.to_string(), text)], Vec::new())
    };
    let mut files = Vec::new();
    for (n, text) in texts {
        let mut text = text.trim_start_matches('\u{feff}').to_string();
        let translated = text.contains(file::WAVESTORM_FORMAT);
        let mut f = file::parse(&text).map_err(|e| format!("{n}: {e}"))?;
        if let Some(t) = embed(&n, &mut f, &pictures)? {
            f = file::parse(&t).map_err(|e| format!("{n}: {e}"))?;
            text = t;
        } else if translated {
            text = file::to_text(&f);
        }
        if is_builtin(&f.id) {
            return Err(format!(
                "{n}: \"{}\" is the id of a built-in theme. Give the theme another \"id\" (or name) to add it.",
                f.id
            ));
        }
        if files.iter().any(|(g, _): &(ThemeFile, String)| g.id == f.id) {
            return Err(format!("{name} holds two themes with the id \"{}\".", f.id));
        }
        files.push((f, text));
    }
    let mut s = lock();
    // Validate the whole new set (themes in one zip may extend each other) before keeping any.
    let mut user = s.user.clone();
    for (f, text) in &files {
        let own = user.iter().find(|u| u.file.id == f.id).map(|u| u.file_name.clone());
        let file_name = own.unwrap_or_else(|| free_name(&f.id, &user, s.dir.as_deref()));
        user.retain(|u| u.file.id != f.id);
        user.push(UserTheme { file: f.clone(), text: text.clone(), file_name });
    }
    if user.len() > MAX_THEMES {
        return Err(format!("At most {MAX_THEMES} custom themes can be added; remove some first."));
    }
    for (f, _) in &files {
        check_in(&user, &f.id)?;
    }
    if let Some(dir) = &s.dir {
        std::fs::create_dir_all(dir).map_err(|e| format!("Cannot create themes folder: {e}"))?;
        for u in user.iter().filter(|u| files.iter().any(|(f, _)| f.id == u.file.id)) {
            let dest = dir.join(&u.file_name);
            let tmp = dir.join(format!(".{}.tmp", u.file_name));
            std::fs::write(&tmp, u.text.as_bytes())
                .and_then(|()| std::fs::rename(&tmp, &dest))
                .map_err(|e| format!("Cannot save theme {}: {e}", u.file.name))?;
        }
    }
    s.user = user;
    s.problems.retain(|p| !files.iter().any(|(f, _)| p.contains(&format!("\"{}\"", f.id))));
    s.generation += 1;
    Ok(files.into_iter().map(|(f, _)| f.id).collect())
}

/// A file name for a new theme that nothing has yet: another theme, or a file that could not be
/// read, may be called like the new theme's id.
fn free_name(id: &str, user: &[UserTheme], dir: Option<&Path>) -> String {
    let taken = |name: &String| {
        user.iter().any(|u| u.file_name.eq_ignore_ascii_case(name)) || dir.is_some_and(|d| d.join(name).symlink_metadata().is_ok())
    };
    let numbered = (2u32..).map(|n| format!("{id}-{n}.json"));
    std::iter::once(format!("{id}.json")).chain(numbered).find(|name| !taken(name)).unwrap_or_default()
}

/// Removes one of the user's themes. Themes extending it stop working until it is back.
pub fn remove(id: &str) {
    let mut s = lock();
    if let Some(i) = s.user.iter().position(|u| u.file.id == id) {
        let u = s.user.remove(i);
        if let Some(dir) = &s.dir {
            let _ = std::fs::remove_file(dir.join(&u.file_name));
        }
        s.generation += 1;
    }
}

/// Theme `id` as a standalone file to share: `(file_name, text)`. If a user theme extends
/// other user themes, those parent values are folded in so the exported file stands alone
/// (extending the nearest built-in theme instead).
pub fn export(id: &str) -> Option<(String, String)> {
    if let Some(f) = builtin_file(id) {
        if !f.images.is_empty() {
            return Some((format!("{id}.json"), file::to_text(f)));
        }
        if let Some(&(_, text)) = BUILTIN.iter().find(|(b, _)| *b == id) {
            return Some((format!("{id}.json"), text.to_string()));
        }
    }
    let s = lock();
    let u = s.user.iter().find(|u| u.file.id == id)?;
    let lookup = |id: &str| builtin_file(id).or_else(|| s.user.iter().find(|u| u.file.id == id).map(|u| &u.file));
    let chain = file::chain(id, &lookup).ok()?;
    let own = chain.iter().take_while(|f| !is_builtin(&f.id)).count();
    if own <= 1 {
        return Some((format!("{id}.json"), u.text.clone()));
    }
    let mut flat = file::merge(&chain[..own]);
    flat.extends = chain.get(own).map(|f| f.id.clone());
    Some((format!("{id}.json"), file::to_text(&flat)))
}

/// The folder holding the user's themes (`<config_dir>/themes`).
pub fn folder() -> PathBuf {
    config_dir().join("themes")
}

/// Reads stored (0) and deflated (8) entries from a zip archive, enforcing size and entry caps.
fn unzip(bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    let bad = || "The zip file is damaged or uses a format Mr. Ripper can't read.".to_string();
    let u16_at = |i: usize| bytes.get(i..i + 2).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize);
    let u32_at = |i: usize| bytes.get(i..i + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let floor = bytes.len().saturating_sub(65_557);
    let eocd = (floor..bytes.len().saturating_sub(21))
        .rev()
        .find(|&i| bytes[i..].starts_with(&[0x50, 0x4b, 0x05, 0x06]))
        .ok_or_else(bad)?;
    let count = u16_at(eocd + 10).ok_or_else(bad)?;
    let mut at = u32_at(eocd + 16).ok_or_else(bad)?;
    let mut out = Vec::new();
    let mut total = 0usize;
    for _ in 0..count {
        if !bytes.get(at..).is_some_and(|b| b.starts_with(&[0x50, 0x4b, 0x01, 0x02])) {
            return Err(bad());
        }
        let method = u16_at(at + 10).ok_or_else(bad)?;
        let packed = u32_at(at + 20).ok_or_else(bad)?;
        let size = u32_at(at + 24).ok_or_else(bad)?;
        let (name_len, extra_len, comment_len) =
            (u16_at(at + 28).ok_or_else(bad)?, u16_at(at + 30).ok_or_else(bad)?, u16_at(at + 32).ok_or_else(bad)?);
        let local = u32_at(at + 42).ok_or_else(bad)?;
        let name = String::from_utf8_lossy(bytes.get(at + 46..at + 46 + name_len).ok_or_else(bad)?).into_owned();
        at += 46 + name_len + extra_len + comment_len;
        let theme = name.to_lowercase().ends_with(".json");
        if name.ends_with('/') || !(theme || decor::is_picture(&name)) {
            continue;
        }
        if out.len() >= MAX_ENTRIES {
            return Err(format!("The zip file holds more than {MAX_ENTRIES} themes and pictures."));
        }
        let cap = if theme { file::MAX_BYTES } else { decor::MAX_IMAGE_BYTES };
        if size > cap {
            return Err(format!("{name} is larger than {} KB.", cap / 1024));
        }
        if !bytes.get(local..).is_some_and(|b| b.starts_with(&[0x50, 0x4b, 0x03, 0x04])) {
            return Err(bad());
        }
        let start = local + 30 + u16_at(local + 26).ok_or_else(bad)? + u16_at(local + 28).ok_or_else(bad)?;
        let data = bytes.get(start..start + packed).ok_or_else(bad)?;
        // What it really unpacks to counts, not what the zip says about it.
        let left = MAX_ZIP_BYTES - total;
        let too_much = || format!("The zip file holds more than {} MB, or {name} is damaged.", MAX_ZIP_BYTES / 1024 / 1024);
        let content = match method {
            0 if data.len() > cap.min(left) => return Err(too_much()),
            0 => data.to_vec(),
            8 => miniz_oxide::inflate::decompress_to_vec_with_limit(data, cap.min(left)).map_err(|_| too_much())?,
            _ => return Err(format!("{name} is compressed in a way Mr. Ripper can't read; zip it again.")),
        };
        total += content.len();
        out.push((name, content));
    }
    Ok(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xffff_ffffu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
            }
        }
        !crc
    }

    pub(crate) fn zip_store(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for &(name, data) in entries {
            let offset = out.len() as u32;
            let crc = crc32(data);
            let len = data.len() as u32;
            let name_bytes = name.as_bytes();
            let header = |buf: &mut Vec<u8>| {
                buf.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
                buf.extend_from_slice(&crc.to_le_bytes());
                buf.extend_from_slice(&len.to_le_bytes());
                buf.extend_from_slice(&len.to_le_bytes());
                buf.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
                buf.extend_from_slice(&[0, 0]);
            };
            out.extend_from_slice(&[0x50, 0x4b, 0x03, 0x04]);
            header(&mut out);
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(data);

            central.extend_from_slice(&[0x50, 0x4b, 0x01, 0x02, 20, 0]);
            header(&mut central);
            central.extend_from_slice(&[0; 10]);
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(name_bytes);
        }
        let dir_offset = out.len() as u32;
        let dir_len = central.len() as u32;
        out.extend_from_slice(&central);
        out.extend_from_slice(&[0x50, 0x4b, 0x05, 0x06, 0, 0, 0, 0]);
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&dir_len.to_le_bytes());
        out.extend_from_slice(&dir_offset.to_le_bytes());
        out.extend_from_slice(&[0, 0]);
        out
    }

    /// Runs `f` with a fresh, unpersisted library (tests share the global state).
    fn fresh<T>(f: impl FnOnce() -> T) -> T {
        static ONE: Mutex<()> = Mutex::new(());
        let _g = ONE.lock().unwrap_or_else(PoisonError::into_inner);
        init(false);
        let r = f();
        init(false);
        r
    }

    #[test]
    fn builtins_resolve_and_list_in_order() {
        for (id, _) in BUILTIN {
            assert!(builtin(id).is_some(), "{id}");
        }
        let ids: Vec<String> = fresh(list).into_iter().map(|l| l.id).collect();
        assert_eq!(ids, ["dark", "light", "midnight", "vinyl", "fjord", "blossom", "mr-dvd"]);
        assert!(builtin("mr-dvd").unwrap().bevel);
        assert!(decor("mr-dvd").unwrap().is_some());
        assert!(!builtin("dark").unwrap().bevel);
        assert!(!builtin("light").unwrap().dark);
        // Exporting mr-dvd produces a standalone JSON with its SVG artwork embedded.
        let (file_name, text) = export("mr-dvd").unwrap();
        assert_eq!(file_name, "mr-dvd.json");
        let parsed = file::parse(&text).unwrap();
        assert!(!parsed.images.is_empty());
    }

    #[test]
    fn import_a_file_and_a_zip() {
        fresh(|| {
            let one = br##"{"format":"mr-ripper-theme/1","name":"Sea Glass","extends":"mr-dvd","colors":{"base":"#002233"}}"##;
            assert_eq!(import("sea.json", one).unwrap(), ["sea-glass"]);
            let t = tokens("sea-glass").unwrap();
            assert!(t.bevel);
            assert_eq!(t.base, eframe::egui::Color32::from_rgb(0, 0x22, 0x33));
            let pack = zip_store(&[
                ("pack/base.json", &br##"{"format":"mr-ripper-theme/1","name":"Base","colors":{"panel":"#123456"}}"##[..]),
                ("pack/child.json", &br#"{"format":"mr-ripper-theme/1","name":"Child","extends":"base"}"#[..]),
                ("pack/README.txt", &b"hello"[..]),
            ]);
            assert_eq!(import("pack.zip", &pack).unwrap(), ["base", "child"]);
            assert_eq!(tokens("child").unwrap().panel, eframe::egui::Color32::from_rgb(0x12, 0x34, 0x56));
            let names: Vec<String> = list().into_iter().map(|l| l.name).collect();
            assert_eq!(names[7..], ["Base", "Child", "Sea Glass"]);
            // A child exported alone carries its parent's values folded in.
            let (file_name, text) = export("child").unwrap();
            assert_eq!(file_name, "child.json");
            let flat = file::parse(&text).unwrap();
            assert_eq!(flat.extends.as_deref(), Some("dark"));
            assert_eq!(flat.colors["panel"], "#123456");
            remove("base");
            assert!(tokens("child").unwrap_err().contains("not installed"));
        });
    }

    #[test]
    fn import_refuses_built_in_ids_and_broken_sets() {
        fresh(|| {
            let e = import("x.json", br#"{"format":"mr-ripper-theme/1","name":"Mr. DVD"}"#).unwrap_err();
            assert!(e.contains("built-in"), "{e}");
            let e = import("x.json", br#"{"format":"mr-ripper-theme/1","name":"x","extends":"nope"}"#).unwrap_err();
            assert!(e.contains("not installed"), "{e}");
            assert!(import("x.zip", b"PK\x03\x04garbage").is_err());
            assert_eq!(list().len(), 7);
        });
    }

    #[test]
    fn zip_pictures_go_into_the_theme() {
        fresh(|| {
            let dot = br#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><circle cx="4" cy="4" r="3"/></svg>"#;
            let theme = br#"{"format":"mr-ripper-theme/1","name":"Beads","extends":"dark",
                "decor":{"window":{"image":"art/bead.svg","slice":3},"disc":{"image":"../pack/art/bead.svg"}}}"#;
            let pack = zip_store(&[
                ("pack/beads.json", &theme[..]),
                ("pack/art/bead.svg", &dot[..]),
                ("pack/art/unused.png", &b"not read"[..]),
            ]);
            assert_eq!(import("beads.zip", &pack).unwrap(), ["beads"]);
            assert!(decor("beads").unwrap().is_some());
            assert!(decor("dark").unwrap().is_none());
            let (_, text) = export("beads").unwrap();
            let f = file::parse(&text).unwrap();
            assert_eq!(f.images.keys().collect::<Vec<_>>(), ["../pack/art/bead.svg", "art/bead.svg"]);
            assert!(f.images["art/bead.svg"].starts_with("data:image/svg+xml;base64,"));
            for (path, want) in [("art/missing.svg", "no picture"), ("../../x.svg", "no picture")] {
                let theme = format!(r#"{{"format":"mr-ripper-theme/1","name":"Lost","decor":{{"button":{{"image":"{path}","slice":1}}}}}}"#);
                let pack = zip_store(&[("lost.json", theme.as_bytes())]);
                let e = import("lost.zip", &pack).unwrap_err();
                assert!(e.contains(want), "{e}");
            }
            let bad = zip_store(&[
                ("bad.json", &br#"{"format":"mr-ripper-theme/1","name":"Bad","decor":{"button":{"image":"x.svg","slice":1}}}"#[..]),
                ("x.svg", &b"<html>"[..]),
            ]);
            assert!(import("bad.zip", &bad).is_err());
            assert!(tokens("bad").is_err());
        });
    }

    #[test]
    fn persists_to_folder_reloads_and_removes() {
        fresh(|| {
            let dir = std::env::temp_dir().join(format!("mr-ripper-themes-test-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            init_in(Some(dir.clone()));
            let json = br##"{"format":"mr-ripper-theme/1","name":"Sunset Deck","colors":{"accent":"#ff5577"}}"##;
            assert_eq!(import("sunset.json", json).unwrap(), ["sunset-deck"]);
            assert!(dir.join("sunset-deck.json").exists());

            // Simulate a restart by reloading from the same folder.
            reload();
            assert!(problems().is_empty(), "{:?}", problems());
            assert_eq!(tokens("sunset-deck").unwrap().accent, eframe::egui::Color32::from_rgb(0xff, 0x55, 0x77));

            // Drop a broken file into the folder and reload: it shows up in problems without breaking valid themes.
            std::fs::write(dir.join("broken.json"), b"{not json").unwrap();
            reload();
            assert!(problems().iter().any(|p| p.contains("broken.json")), "{:?}", problems());
            assert!(tokens("sunset-deck").is_ok());

            remove("sunset-deck");
            assert!(!dir.join("sunset-deck.json").exists());
            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    #[test]
    fn the_documented_example_imports() {
        let root = "../../docs/theme-example/crt-arcade/";
        let read = |p: &str| std::fs::read(format!("{}/{root}{p}", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let names = ["crt-arcade.json", "pictures/frame.svg", "pictures/grid.svg", "pictures/badge.svg", "pictures/disc.svg"];
        let files: Vec<(&str, Vec<u8>)> = names.iter().map(|n| (*n, read(n))).collect();
        let entries: Vec<(&str, &[u8])> = files.iter().map(|(n, b)| (*n, b.as_slice())).collect();
        fresh(|| {
            assert_eq!(import("crt-arcade.zip", &zip_store(&entries)).unwrap(), ["crt-arcade"]);
            assert!(decor("crt-arcade").unwrap().is_some());
            assert!(tokens("crt-arcade").unwrap().dark);
        });
        // Also imports directly from the unzipped folder JSON beside its pictures/.
        fresh(|| {
            let path = std::path::PathBuf::from(format!("{}/{root}crt-arcade.json", env!("CARGO_MANIFEST_DIR")));
            assert_eq!(import_file(&path).unwrap(), ["crt-arcade"]);
            assert!(decor("crt-arcade").unwrap().is_some());
        });
    }

    #[test]
    fn wavestorm_zip_imports_as_native_theme() {
        fresh(|| {
            let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><circle cx="8" cy="8" r="6" fill="#ff4fa8"/></svg>"##;
            let ws_json = br##"{
                "format": "wavestorm-theme/1",
                "name": "Pink Sparkle",
                "extends": "glass",
                "dark": false,
                "colors": { "face": "#ff8cc6", "canvas": "#ffd6ea", "chart_bg": "#fff0f7", "select": "#e6007e", "text": "#4a0630" },
                "decor": {
                    "window": { "image": "pictures/rhinestones.svg", "slice": 4, "width": 8, "outset": 6 },
                    "backdrop": { "image": "pictures/quilt.svg" },
                    "ornaments": [{ "image": "pictures/flower.svg", "on": "canvas", "at": "bottom-right", "size": 40 }],
                    "nodes": { "subcat": { "image": "pictures/gem-pink.svg" } },
                    "icons": { "help": "pictures/icons/help.svg" }
                }
            }"##;
            let pack = zip_store(&[
                ("pink-sparkle.json", &ws_json[..]),
                ("pictures/rhinestones.svg", &svg[..]),
                ("pictures/quilt.svg", &svg[..]),
                ("pictures/flower.svg", &svg[..]),
                ("pictures/gem-pink.svg", &svg[..]),
                ("pictures/icons/help.svg", &svg[..]),
            ]);
            assert_eq!(import("fun.zip", &pack).unwrap(), ["pink-sparkle"]);
            let t = tokens("pink-sparkle").unwrap();
            assert!(!t.dark);
            assert_eq!(t.side, eframe::egui::Color32::from_rgb(0xff, 0x8c, 0xc6));
            assert_eq!(t.accent, eframe::egui::Color32::from_rgb(0xe6, 0x00, 0x7e));
            assert!(decor("pink-sparkle").unwrap().is_some());
            // Stored/exported theme is standalone native mr-ripper-theme/1 JSON with SVGs embedded.
            let (_, exported) = export("pink-sparkle").unwrap();
            assert!(exported.contains(file::FORMAT));
            let parsed = file::parse(&exported).unwrap();
            assert!(parsed.images.contains_key("pictures/rhinestones.svg"));
            assert!(parsed.images.contains_key("pictures/gem-pink.svg"));
            assert!(!parsed.images.contains_key("pictures/icons/help.svg"));
        });
    }

    #[test]
    fn a_new_theme_never_takes_the_file_of_another() {
        fresh(|| {
            let dir = std::env::temp_dir().join(format!("mr-ripper-themes-names-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("night.json"), r#"{"format":"mr-ripper-theme/1","name":"My Hand Made"}"#).unwrap();
            std::fs::write(dir.join("day.json"), "{a typo").unwrap();
            init_in(Some(dir.clone()));
            for name in ["Night", "Day", "Night"] {
                import("x.json", format!(r#"{{"format":"mr-ripper-theme/1","name":"{name}"}}"#).as_bytes()).unwrap();
            }
            reload();
            assert!(["my-hand-made", "night", "day"].iter().all(|id| tokens(id).is_ok()));
            assert_eq!(std::fs::read_to_string(dir.join("day.json")).unwrap(), "{a typo");
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 4);
            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    #[test]
    fn a_zip_that_understates_its_size_is_refused() {
        // Many entries share one run of zeros and claim to unpack to a single byte.
        let packed = miniz_oxide::deflate::compress_to_vec(&vec![0; 1 << 20], 9);
        let mut zip = vec![0x50, 0x4b, 0x03, 0x04];
        zip.extend_from_slice(&[0; 26]);
        zip.extend_from_slice(&packed);
        let dir = zip.len();
        for _ in 0..200 {
            let mut entry = [0; 46];
            entry[..4].copy_from_slice(&[0x50, 0x4b, 0x01, 0x02]);
            entry[10] = 8;
            entry[20..24].copy_from_slice(&(packed.len() as u32).to_le_bytes());
            entry[24] = 1;
            entry[28] = 5;
            zip.extend_from_slice(&entry);
            zip.extend_from_slice(b"x.png");
        }
        zip.extend_from_slice(&[0x50, 0x4b, 0x05, 0x06, 0, 0, 0, 0, 200, 0, 200, 0, 0, 0, 0, 0]);
        zip.extend_from_slice(&(dir as u32).to_le_bytes());
        zip.extend_from_slice(&[0, 0]);
        assert!(unzip(&zip).unwrap_err().contains("32 MB"));
    }

    #[test]
    fn zip_paths() {
        assert_eq!(zip_path("pack/a.json", "pics/b.png").as_deref(), Some("pack/pics/b.png"));
        assert_eq!(zip_path("pack/a.json", "./../b.png").as_deref(), Some("b.png"));
        assert_eq!(zip_path("a.json", "../b.png"), None);
    }

    #[test]
    fn deflated_zips_are_read() {
        let text = br##"{"format":"mr-ripper-theme/1","name":"Packed","colors":{"panel":"#010203"}}"##;
        let packed = miniz_oxide::deflate::compress_to_vec(text, 6);
        let name = b"packed.json";
        let crc = crc32(text);
        let mut z = Vec::new();
        let local = |z: &mut Vec<u8>| {
            z.extend_from_slice(&[20, 0, 0, 0, 8, 0, 0, 0, 0, 0]);
            z.extend_from_slice(&crc.to_le_bytes());
            z.extend_from_slice(&(packed.len() as u32).to_le_bytes());
            z.extend_from_slice(&(text.len() as u32).to_le_bytes());
            z.extend_from_slice(&(name.len() as u16).to_le_bytes());
            z.extend_from_slice(&[0, 0]);
        };
        z.extend_from_slice(&[0x50, 0x4b, 0x03, 0x04]);
        local(&mut z);
        z.extend_from_slice(name);
        z.extend_from_slice(&packed);
        let dir = z.len();
        z.extend_from_slice(&[0x50, 0x4b, 0x01, 0x02, 20, 0]);
        local(&mut z);
        z.extend_from_slice(&[0; 14]);
        z.extend_from_slice(name);
        let dir_len = z.len() - dir;
        z.extend_from_slice(&[0x50, 0x4b, 0x05, 0x06, 0, 0, 0, 0, 1, 0, 1, 0]);
        z.extend_from_slice(&(dir_len as u32).to_le_bytes());
        z.extend_from_slice(&(dir as u32).to_le_bytes());
        z.extend_from_slice(&[0, 0]);
        let files = unzip(&z).unwrap();
        assert_eq!(files, [("packed.json".to_string(), text.to_vec())]);
    }
}
