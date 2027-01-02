//! Detecting ROM game discs and generating cross-platform (Windows + Linux) launchers.
use crate::naming::sanitize_component;
use crate::titles;
use mrr_core::{DiscFs, Error, GameInfo, GamePlatform, Result};
use serde::Serialize;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Everything detected about a game disc during scanning.
#[derive(Clone, Debug, PartialEq)]
pub struct DetectedGame {
    pub title: String,
    pub info: GameInfo,
}

#[derive(Default)]
struct Autorun {
    open: Option<String>,
    icon: Option<String>,
    icon_index: i32,
    label: Option<String>,
}

/// Inspects a disc's filesystem to see whether it holds a PC or console ROM game.
pub fn detect(fs: &mut dyn DiscFs, has_audio_tracks: bool) -> Option<DetectedGame> {
    let volume_label = fs.volume_label().trim().to_owned();
    let mut files = Vec::new();
    let mut total_files = 0u64;
    walk(fs, "", 0, 3, &mut files, &mut total_files, &mut { MOST_ENTRIES });
    if total_files == 0 {
        return None;
    }

    let lower_map: BTreeMap<String, String> = files
        .iter()
        .map(|p| (p.to_ascii_lowercase(), p.clone()))
        .collect();

    // 1. Console ROM discs (PS1, PS2, PSP, GameCube/Wii).
    if let Some(sys_cnf) = lower_map.get("system.cnf") {
        let text = read_text_lossy(fs, sys_cnf, 16 * 1024);
        let upper = text.to_ascii_uppercase();
        let platform = if upper.contains("BOOT2") {
            GamePlatform::PlayStation2
        } else {
            GamePlatform::PlayStation
        };
        let title = clean_game_title(None, None, &volume_label);
        return Some(DetectedGame {
            title,
            info: GameInfo {
                platform,
                volume_label,
                has_audio_tracks,
                files: total_files,
                ..Default::default()
            },
        });
    }
    if lower_map.contains_key("psp_game/param.sfo") {
        let title = clean_game_title(None, None, &volume_label);
        return Some(DetectedGame {
            title,
            info: GameInfo {
                platform: GamePlatform::Psp,
                volume_label,
                has_audio_tracks,
                files: total_files,
                ..Default::default()
            },
        });
    }
    // GameCube and Wii discs have no ISO 9660 / UDF filesystem: see `detect_nintendo`.

    // 2. Windows / DOS PC discs.
    let autorun = lower_map
        .get("autorun.inf")
        .map(|p| parse_autorun(&read_text_lossy(fs, p, 32 * 1024)))
        .unwrap_or_default();

    let autorun_open = autorun
        .open
        .as_deref()
        .and_then(|raw| resolve_disc_path(raw, &lower_map));
    let named_icon = autorun.icon.as_deref().and_then(|raw| resolve_disc_path(raw, &lower_map));
    let icon_index = if named_icon.is_some() { autorun.icon_index } else { 0 };
    let autorun_icon = named_icon.or_else(|| find_root_icon(&files));

    let setup_app_name = files
        .iter()
        .find(|p| file_name_lower(p) == "setup.ini")
        .and_then(|p| parse_setup_ini_app_name(&read_text_lossy(fs, p, 32 * 1024)));

    let installer = find_installer(&files);
    let direct_exe = find_direct_executable(&files, autorun_open.as_deref(), installer.as_deref());

    // Classify executable binaries on the disc (PE Windows vs 16/32-bit DOS).
    let mut has_pe = false;
    let mut has_mz_only = false;
    let mut probe_candidates: Vec<&str> = Vec::new();
    if let Some(p) = autorun_open.as_deref() {
        probe_candidates.push(p);
    }
    if let Some(p) = installer.as_deref() {
        probe_candidates.push(p);
    }
    if let Some(p) = direct_exe.as_deref() {
        probe_candidates.push(p);
    }
    for p in files.iter().filter(|p| p.to_ascii_lowercase().ends_with(".exe")).take(8) {
        if !probe_candidates.contains(&p.as_str()) {
            probe_candidates.push(p.as_str());
        }
    }
    for path in probe_candidates {
        match classify_exe(fs, path) {
            ExeKind::WindowsPe => has_pe = true,
            ExeKind::DosMz => has_mz_only = true,
            ExeKind::Other => {}
        }
    }

    // Driver, software and office discs also carry autorun.inf, setup.exe and InstallShield
    // cabinets, so a runnable program alone does not make a game: it also needs files that
    // games ship and other software does not (DirectX runtimes, game video, game archives).
    if looks_like_driver_or_software(&files) {
        return None;
    }
    let has_dos_markers = files.iter().any(|p| {
        let name = file_name_lower(p);
        matches!(name.as_str(), "dos4gw.exe" | "dos32a.exe" | "pmodew.exe" | "dosbox.conf")
    });
    let game_markers = has_game_markers(&files);
    let has_win_program = autorun_open.is_some() || installer.is_some() || has_pe;

    let platform = if has_pe && game_markers {
        GamePlatform::WindowsPc
    } else if has_dos_markers || (has_mz_only && game_markers) {
        GamePlatform::DosPc
    } else if has_win_program && game_markers {
        GamePlatform::WindowsPc
    } else {
        return None;
    };

    let win_compat = if platform == GamePlatform::WindowsPc {
        detect_win_compat(fs, &files)
    } else {
        String::new()
    };

    let title = clean_game_title(setup_app_name.as_deref(), autorun.label.as_deref(), &volume_label);

    Some(DetectedGame {
        title,
        info: GameInfo {
            platform,
            volume_label,
            autorun: autorun_open,
            installer,
            executable: direct_exe,
            icon: autorun_icon,
            icon_index,
            win_compat,
            has_audio_tracks,
            files: total_files,
        },
    })
}

fn walk(fs: &mut dyn DiscFs, dir: &str, depth: usize, max_depth: usize, files: &mut Vec<String>, total_files: &mut u64, left: &mut usize) {
    if depth > DEEPEST {
        // A folder that holds itself. Two of those would have more ways through them than anyone can count.
        *left = 0;
        return;
    }
    let Ok(entries) = fs.list(dir) else { return };
    for entry in entries {
        if *left == 0 {
            return;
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
            // Go all the way down so `total_files` counts every file, but list only the
            // shallow ones: detection looks no deeper than `max_depth` folders.
            walk(fs, &path, depth + 1, max_depth, files, total_files, left);
        } else {
            *total_files += 1;
            if depth <= max_depth && files.len() < 4000 {
                files.push(path);
            }
        }
    }
}

/// File types that games ship and other software rarely does.
fn has_game_markers(files: &[String]) -> bool {
    const GAME_EXTENSIONS: &[&str] = &[
        ".bik", ".bk2", ".smk", ".pak", ".pk3", ".pk4", ".vpk", ".wad", ".grp", ".big", ".mix", ".rff", ".lfd", ".xmi", ".sav",
    ];
    files.iter().any(|p| {
        let lower = p.to_ascii_lowercase();
        let name = file_name_lower(p);
        lower.split('/').any(|part| part.starts_with("directx") || part == "dx7" || part == "dx8" || part == "dx9" || part == "dxsetup")
            || name == "dxsetup.exe"
            || name == "dos4gw.exe"
            || name == "binkw32.dll"
            || name == "smackw32.dll"
            || GAME_EXTENSIONS.iter().any(|ext| name.ends_with(ext))
    })
}

/// A driver package (.inf with a signed .cat catalogue) or a folder named for drivers.
fn looks_like_driver_or_software(files: &[String]) -> bool {
    let outside_redist = |p: &&String| {
        let lower = p.to_ascii_lowercase();
        !(lower.contains("directx") || lower.contains("redist") || lower.contains("dxsetup"))
    };
    let has_driver_dir = files.iter().filter(outside_redist).any(|p| {
        let lower = p.to_ascii_lowercase();
        let mut parts: Vec<&str> = lower.split('/').collect();
        parts.pop();
        parts.iter().any(|d| matches!(*d, "driver" | "drivers" | "drv" | "x64drivers" | "win64drivers"))
    });
    let has_inf = files.iter().filter(outside_redist).any(|p| {
        let name = file_name_lower(p);
        name.ends_with(".inf") && name != "autorun.inf"
    });
    let has_cat = files.iter().filter(outside_redist).any(|p| file_name_lower(p).ends_with(".cat"));
    has_driver_dir || (has_inf && has_cat)
}

/// GameCube and Wii discs have no PC filesystem; they are told apart by the magic number
/// in their disc header (the first 0x60 bytes of the image).
pub fn detect_nintendo(header: &[u8]) -> Option<DetectedGame> {
    if header.len() < 0x60 {
        return None;
    }
    let word = |at: usize| u32::from_be_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]]);
    let platform = if word(0x18) == 0x5D1C_9EA3 {
        GamePlatform::Wii
    } else if word(0x1C) == 0xC233_9F3D {
        GamePlatform::GameCube
    } else {
        return None;
    };
    let game_id: String = header[0..6].iter().filter(|b| b.is_ascii_alphanumeric()).map(|&b| b as char).collect();
    let name_bytes = &header[0x20..header.len().min(0x20 + 0x3E0)];
    let end = name_bytes.iter().position(|&b| b == 0).unwrap_or(name_bytes.len());
    let name: String = String::from_utf8_lossy(&name_bytes[..end]).chars().filter(|c| !c.is_control()).collect();
    let name = name.trim();
    let title = if name.is_empty() { if game_id.is_empty() { "Game".to_owned() } else { game_id.clone() } } else { name.to_owned() };
    Some(DetectedGame {
        title,
        info: GameInfo { platform, volume_label: game_id, files: 0, ..Default::default() },
    })
}

/// The name of a game's output folder, before `unique_path` makes it unique: the name the
/// user typed, else the detected name, else "Game". Shared by the rip and its preview.
pub fn folder_name(requested: &str, disc_name: &str) -> String {
    let raw = if !requested.trim().is_empty() {
        requested.trim()
    } else if !disc_name.trim().is_empty() {
        disc_name.trim()
    } else {
        "Game"
    };
    sanitize_component(raw)
}

/// Removes line breaks, other control characters and double quotes from text written into
/// line-based files (.desktop, dosbox.conf) that have no quoting of their own.
fn line_safe(s: &str) -> String {
    s.chars().filter(|c| !c.is_control() && *c != '"').collect()
}

fn file_name_lower(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase()
}

fn depth_of(path: &str) -> usize {
    path.bytes().filter(|&b| b == b'/').count()
}

fn read_text_lossy(fs: &mut dyn DiscFs, path: &str, max_bytes: usize) -> String {
    let Ok(mut reader) = fs.open(path) else { return String::new() };
    let mut buf = vec![0u8; max_bytes];
    let n = reader.read(&mut buf).unwrap_or(0);
    buf.truncate(n);
    String::from_utf8_lossy(&buf).into_owned()
}

fn parse_autorun(text: &str) -> Autorun {
    let mut out = Autorun::default();
    let mut in_section = false;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_section = line[1..line.len() - 1].trim().eq_ignore_ascii_case("autorun");
            continue;
        }
        if !in_section {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else { continue };
        let key = key.trim().to_ascii_lowercase();
        let val = val.trim();
        match key.as_str() {
            "open" | "shellexecute" if out.open.is_none() => {
                let target = strip_exe_args(val);
                if !target.is_empty() {
                    out.open = Some(target);
                }
            }
            "icon" if out.icon.is_none() => {
                let (target, index) = val.rsplit_once(',').unwrap_or((val, ""));
                let target = target.trim().trim_matches('"').trim();
                if !target.is_empty() {
                    out.icon = Some(target.to_owned());
                    out.icon_index = index.trim().parse().unwrap_or(0);
                }
            }
            "label" if out.label.is_none() => {
                let label = val.trim_matches('"').trim();
                if !label.is_empty() {
                    out.label = Some(label.to_owned());
                }
            }
            _ => {}
        }
    }
    out
}

/// The number of the icon that a disc's `autorun.inf` asks for.
pub(crate) fn icon_index(fs: &mut dyn DiscFs) -> i32 {
    parse_autorun(&read_text_lossy(fs, "autorun.inf", 32 * 1024)).icon_index
}

fn strip_exe_args(val: &str) -> String {
    let trimmed = val.trim();
    if let Some(rest) = trimmed.strip_prefix('"') {
        return rest.split('"').next().unwrap_or("").trim().to_owned();
    }
    // Preserve spaces in filenames ending in .exe/.bat/.msi/.com if present, otherwise first token.
    let lower = trimmed.to_ascii_lowercase();
    for ext in [".exe", ".bat", ".com", ".msi"] {
        if let Some(pos) = lower.find(ext) {
            return trimmed[..pos + ext.len()].trim().to_owned();
        }
    }
    trimmed.split_whitespace().next().unwrap_or("").to_owned()
}

fn parse_setup_ini_app_name(text: &str) -> Option<String> {
    for line in text.lines() {
        let line = line.trim();
        if let Some((k, v)) = line.split_once('=')
            && k.trim().eq_ignore_ascii_case("appname")
        {
            let name = v.trim().trim_matches('"').trim();
            if !name.is_empty() {
                return Some(name.to_owned());
            }
        }
    }
    None
}

fn resolve_disc_path(raw: &str, lower_map: &BTreeMap<String, String>) -> Option<String> {
    let normalized = raw.replace('\\', "/");
    let trimmed = normalized.trim_start_matches("./").trim_start_matches('/');
    let key = trimmed.to_ascii_lowercase();
    lower_map.get(&key).cloned()
}

fn find_root_icon(files: &[String]) -> Option<String> {
    files
        .iter()
        .filter(|p| depth_of(p) <= 1 && p.to_ascii_lowercase().ends_with(".ico"))
        .min_by_key(|p| depth_of(p))
        .cloned()
}

fn find_installer(files: &[String]) -> Option<String> {
    let mut candidates: Vec<(usize, usize, &String)> = Vec::new();
    for path in files {
        let lower = path.to_ascii_lowercase();
        // Skip DirectX / Acrobat / redistributable installers.
        if lower.contains("directx")
            || lower.contains("redist")
            || lower.contains("manual")
            || lower.contains("acrobat")
            || lower.contains("vcredist")
        {
            continue;
        }
        let name = file_name_lower(path);
        let priority = match name.as_str() {
            "setup.exe" => 0,
            "install.exe" => 1,
            "setup.msi" => 2,
            "install.bat" => 3,
            n if n.ends_with(".msi") => 4,
            _ => continue,
        };
        candidates.push((depth_of(path), priority, path));
    }
    candidates.sort_by_key(|(d, p, _)| (*d, *p));
    candidates.first().map(|(_, _, p)| (*p).clone())
}

fn find_direct_executable(files: &[String], autorun: Option<&str>, installer: Option<&str>) -> Option<String> {
    let skip_names = [
        "setup.exe",
        "install.exe",
        "dxsetup.exe",
        "browse.exe",
        "autorun.exe",
        "launcher.exe",
        "unins000.exe",
        "uninstall.exe",
        "ar405eng.exe",
        "dos4gw.exe",
        // Copy protection, InstallShield and runtime installers that sit beside the game.
        "_isdel.exe",
        "clokspl.exe",
        "dxmedia.exe",
    ];
    let mut candidates: Vec<(usize, &String)> = files
        .iter()
        .filter(|p| {
            let lower = p.to_ascii_lowercase();
            if !(lower.ends_with(".exe") || lower.ends_with(".bat") || lower.ends_with(".com")) {
                return false;
            }
            if lower.contains("directx") || lower.contains("manual") || lower.contains("redist") {
                return false;
            }
            if autorun.is_some_and(|a| a.eq_ignore_ascii_case(p)) || installer.is_some_and(|i| i.eq_ignore_ascii_case(p)) {
                return false;
            }
            let name = file_name_lower(p);
            !skip_names.contains(&name.as_str()) && !name.contains("install")
        })
        .map(|p| (depth_of(p), p))
        .collect();
    candidates.sort_by_key(|(d, _)| *d);
    candidates.first().map(|(_, p)| (*p).clone())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExeKind {
    WindowsPe,
    DosMz,
    Other,
}

fn classify_exe(fs: &mut dyn DiscFs, path: &str) -> ExeKind {
    let Ok(mut f) = fs.open(path) else { return ExeKind::Other };
    let mut header = [0u8; 64];
    if f.read_exact(&mut header).is_err() || &header[0..2] != b"MZ" {
        return ExeKind::Other;
    }
    let pe_offset = u32::from_le_bytes([header[60], header[61], header[62], header[63]]) as u64;
    if (64..1024 * 1024).contains(&pe_offset) {
        let mut sig = [0u8; 4];
        if f.seek(std::io::SeekFrom::Start(pe_offset)).is_ok()
            && f.read_exact(&mut sig).is_ok()
            && (&sig == b"PE\0\0" || &sig[0..2] == b"NE")
        {
            return ExeKind::WindowsPe;
        }
    }
    ExeKind::DosMz
}

fn detect_win_compat(fs: &mut dyn DiscFs, files: &[String]) -> String {
    let joined = files.iter().map(|p| p.to_ascii_lowercase()).collect::<Vec<_>>();
    let has_dx_old = joined.iter().any(|p| {
        p.contains("directx5")
            || p.contains("directx6")
            || p.contains("directx7")
            || p.contains("directx8")
            || p.contains("dx7")
            || p.contains("dx8")
    });
    if has_dx_old {
        return "win98".into();
    }
    if joined.iter().any(|p| p.contains("directx9") || p.contains("dx9")) {
        return "winxp".into();
    }
    if let Some(readme) = files.iter().find(|p| file_name_lower(p) == "readme.txt") {
        let text = read_text_lossy(fs, readme, 16 * 1024).to_ascii_lowercase();
        let has_9x = text.contains("windows 95") || text.contains("windows 98") || text.contains("windows me");
        let has_modern = text.contains("windows vista") || text.contains("windows 7") || text.contains("windows 10");
        if has_9x && !has_modern {
            return if text.contains("windows xp") { "winxp".into() } else { "win98".into() };
        }
        if text.contains("windows xp") && !has_modern {
            return "winxp".into();
        }
    }
    "win10".into()
}

fn clean_game_title(setup_app_name: Option<&str>, autorun_label: Option<&str>, volume_label: &str) -> String {
    if let Some(name) = setup_app_name.map(str::trim).filter(|s| !s.is_empty()) {
        return name.to_owned();
    }
    if let Some(label) = autorun_label.map(str::trim).filter(|s| !s.is_empty()) {
        return label.to_owned();
    }
    let trimmed = volume_label.trim();
    if trimmed.is_empty() {
        return "Game".to_owned();
    }
    // Preserve intentional mixed-case labels like "LEGO Island 2"; only clean ALL_CAPS labels.
    if trimmed.chars().any(|c| c.is_ascii_lowercase()) && !trimmed.contains('_') {
        trimmed.to_owned()
    } else {
        titles::clean_label(trimmed)
    }
}

/// Slug used for per-game Wine prefixes / Windows local data folders.
pub fn slugify(name: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            dash = false;
        } else if !out.is_empty() && !dash {
            out.push('-');
            dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() { "game".into() } else { trimmed.to_owned() }
}

/// Lists the sectors of the disc that cannot be read, which the ISO itself has no way to show.
/// Copy protection such as SafeDisc looks for exactly these errors.
pub const BAD_SECTORS_FILE: &str = "bad-sectors.txt";
/// The names of the files those sectors belong to, if they belong to any.
pub const DAMAGED_FILES_FILE: &str = "damaged-files.txt";

/// More than any real disc has: folders within folders, and entries in all of them.
pub(crate) const DEEPEST: usize = 32;
pub(crate) const MOST_ENTRIES: usize = 500_000;

/// One `first last` pair per line for a sorted list of sectors.
pub fn sector_ranges(sectors: &[u64]) -> String {
    sectors.chunk_by(|a, b| a + 1 == *b).map(|run| format!("{} {}\n", run[0], run[run.len() - 1])).collect()
}

/// Manifest written into `<game_dir>/game.json` and read by `play.sh` and `Play.ps1`.
#[derive(Serialize)]
struct Manifest<'a> {
    title: &'a str,
    slug: &'a str,
    platform: GamePlatform,
    volume_label: &'a str,
    iso_file: &'a str,
    disc_dir: Option<&'a str>,
    autorun: Option<&'a str>,
    installer: Option<&'a str>,
    executable: Option<&'a str>,
    win_compat: &'a str,
    has_audio_tracks: bool,
}

/// Writes `game.json`, Linux (`play.sh`, `.desktop`), Windows (`Play.bat`, `Play.ps1`),
/// optional `dosbox.conf`, and `README.txt` into `game_dir`.
pub fn write_bundle(
    game_dir: &Path,
    title: &str,
    info: &GameInfo,
    iso_file: Option<&str>,
    has_disc_dir: bool,
    icon_file: Option<&str>,
) -> Result<Vec<(PathBuf, u64)>> {
    let mut written = Vec::new();
    let slug = slugify(title);

    let manifest = Manifest {
        title,
        slug: &slug,
        platform: info.platform,
        volume_label: &info.volume_label,
        iso_file: iso_file.unwrap_or(""),
        disc_dir: has_disc_dir.then_some("disc"),
        autorun: info.autorun.as_deref(),
        installer: info.installer.as_deref(),
        executable: info.executable.as_deref(),
        win_compat: if info.win_compat.is_empty() { "win10" } else { &info.win_compat },
        has_audio_tracks: info.has_audio_tracks,
    };
    let json = serde_json::to_string_pretty(&manifest).map_err(|e| Error::other(format!("manifest json: {e}")))?;
    write_tracked(game_dir.join("game.json"), json.as_bytes(), false, &mut written)?;

    if info.platform == GamePlatform::DosPc {
        let conf = dosbox_conf(info, iso_file, has_disc_dir);
        write_tracked(game_dir.join("dosbox.conf"), conf.as_bytes(), false, &mut written)?;
    }

    let linux_sh = linux_launcher(title, &slug, info, iso_file, has_disc_dir);
    write_tracked(game_dir.join("play.sh"), linux_sh.as_bytes(), true, &mut written)?;

    let win_bat = windows_bat();
    write_tracked(game_dir.join("Play.bat"), win_bat.as_bytes(), false, &mut written)?;

    let win_ps1 = windows_ps1(title, &slug, info, iso_file, has_disc_dir);
    // Windows PowerShell 5.1 reads a .ps1 without a byte order mark in the ANSI code page,
    // which garbles any name outside ASCII.
    let win_ps1 = format!("\u{feff}{win_ps1}");
    write_tracked(game_dir.join("Play.ps1"), win_ps1.as_bytes(), false, &mut written)?;

    written.push(write_desktop(game_dir, game_dir, title, icon_file)?);

    let readme = readme_text(title, info, iso_file, has_disc_dir);
    write_tracked(game_dir.join("README.txt"), readme.as_bytes(), false, &mut written)?;

    sync_dir(game_dir);
    Ok(written)
}

/// Writes the menu entry into `made_in`. It names the icon by its full path, in the folder the game will be in.
pub fn write_desktop(made_in: &Path, folder: &Path, title: &str, icon_file: Option<&str>) -> Result<(PathBuf, u64)> {
    let mut written = Vec::new();
    let text = linux_desktop(folder, title, icon_file);
    write_tracked(made_in.join(format!("{}.desktop", sanitize_component(title))), text.as_bytes(), true, &mut written)?;
    Ok(written.remove(0))
}

fn write_tracked(path: PathBuf, data: &[u8], executable: bool, written: &mut Vec<(PathBuf, u64)>) -> Result<()> {
    use std::io::Write;
    let mut file = std::fs::File::create(&path)?;
    file.write_all(data)?;
    file.sync_all()?;
    #[cfg(unix)]
    if executable {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = file.metadata()?.permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms)?;
    }
    #[cfg(not(unix))]
    let _ = executable;
    written.push((path, data.len() as u64));
    Ok(())
}

/// Fsync a directory on Unix so newly created file entries survive sudden power loss or reboot.
pub fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(handle) = std::fs::File::open(dir) {
        let _ = handle.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

/// PowerShell takes curly quotes for straight ones, so a disc called `Kid’s Game` would end the text there and the rest of
/// its name would be run.
fn ps_quote(s: &str) -> String {
    let mut out = String::from("'");
    for c in s.chars() {
        if matches!(c, '\'' | '\u{2018}'..='\u{201B}') {
            out.push(c);
        }
        out.push(c);
    }
    out + "'"
}

fn win_rel(p: &str) -> String {
    p.replace('/', "\\")
}

fn linux_desktop(game_dir: &Path, title: &str, icon_file: Option<&str>) -> String {
    let title = line_safe(title);
    let icon_line = match icon_file {
        Some(name) => format!("Icon={}\n", line_safe(&game_dir.join(name).display().to_string())),
        None => "Icon=applications-games\n".into(),
    };
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name={title}\n\
         Comment=Play {title} (ripped with Mr. Ripper)\n\
         Exec=sh -c 'cd \"$(dirname \"$1\")\" && exec ./play.sh' -- %k\n\
         {icon_line}\
         Terminal=false\n\
         Categories=Game;\n"
    )
}

fn dosbox_conf(info: &GameInfo, iso_file: Option<&str>, has_disc_dir: bool) -> String {
    // DOSBox has no escaping inside quotes, so names lose line breaks and double quotes.
    let mount_d = if let Some(iso) = iso_file {
        format!("imgmount d \"{}\" -t iso", line_safe(iso))
    } else if has_disc_dir {
        format!("mount d \"disc\" -t cdrom -label \"{}\"", line_safe(&info.volume_label))
    } else {
        String::new()
    };
    let start_cmd = info
        .executable
        .as_deref()
        .or(info.installer.as_deref())
        .or(info.autorun.as_deref())
        .map(|p| line_safe(&win_rel(p)))
        .unwrap_or_default();
    format!(
        "[sdl]\r\n\
         fullscreen=false\r\n\
         autolock=true\r\n\
         \r\n\
         [cpu]\r\n\
         core=auto\r\n\
         cycles=auto\r\n\
         \r\n\
         [autoexec]\r\n\
         @echo off\r\n\
         mount c \"dos-drive\"\r\n\
         {mount_d}\r\n\
         d:\r\n\
         echo Mounted game disc on D: and save drive on C:\r\n\
         {start_cmd}\r\n"
    )
}

fn linux_launcher(title: &str, slug: &str, info: &GameInfo, iso_file: Option<&str>, has_disc_dir: bool) -> String {
    match info.platform {
        GamePlatform::WindowsPc | GamePlatform::Generic => linux_wine_launcher(title, slug, info, iso_file, has_disc_dir),
        GamePlatform::DosPc => format!(
            "#!/usr/bin/env bash\n\
             set -euo pipefail\n\
             TITLE={title_q}\n\
             DIR=\"$(cd \"$(dirname \"$0\")\" && pwd)\"\n\
             cd \"$DIR\"\n\
             mkdir -p \"$DIR/dos-drive\"\n\
             for bin in dosbox-x dosbox-staging dosbox; do\n\
               if command -v \"$bin\" >/dev/null 2>&1; then\n\
                 exec \"$bin\" -conf \"$DIR/dosbox.conf\" \"$@\"\n\
               fi\n\
             done\n\
             echo \"DOSBox is required to play $TITLE. Install it with: sudo apt install dosbox\" >&2\n\
             exit 1\n",
            title_q = sh_quote(title),
        ),
        GamePlatform::PlayStation => linux_console_launcher(title, iso_file.unwrap_or(""), &["duckstation-qt", "duckstation", "retroarch"]),
        GamePlatform::PlayStation2 => linux_console_launcher(title, iso_file.unwrap_or(""), &["pcsx2-qt", "pcsx2", "retroarch"]),
        GamePlatform::Psp => linux_console_launcher(title, iso_file.unwrap_or(""), &["PPSSPPSDL", "ppsspp", "retroarch"]),
        GamePlatform::GameCube | GamePlatform::Wii => linux_console_launcher(title, iso_file.unwrap_or(""), &["dolphin-emu", "retroarch"]),
    }
}

fn linux_console_launcher(title: &str, iso_file: &str, emulators: &[&str]) -> String {
    let list = emulators.join(" ");
    let title_q = sh_quote(title);
    let iso_q = sh_quote(iso_file);
    format!(
        "#!/usr/bin/env bash\n\
         set -euo pipefail\n\
         TITLE={title_q}\n\
         DIR=\"$(cd \"$(dirname \"$0\")\" && pwd)\"\n\
         ISO=\"$DIR/\"{iso_q}\n\
         for bin in {list}; do\n\
           if command -v \"$bin\" >/dev/null 2>&1; then\n\
             exec \"$bin\" \"$ISO\" \"$@\"\n\
           fi\n\
         done\n\
         echo \"Install an emulator ({list}) to play $TITLE.\" >&2\n\
         echo \"Disc image: $ISO\" >&2\n\
         exit 1\n"
    )
}

fn linux_wine_launcher(title: &str, slug: &str, info: &GameInfo, iso_file: Option<&str>, _has_disc_dir: bool) -> String {
    let title_q = sh_quote(title);
    let slug_q = sh_quote(slug);
    let safe_desktop_q = sh_quote(&format!("{}.desktop", sanitize_component(title)));
    let label_q = sh_quote(&info.volume_label);
    let iso_q = sh_quote(iso_file.unwrap_or(""));
    let installer_q = sh_quote(&info.installer.as_deref().map(win_rel).unwrap_or_default());
    let autorun_q = sh_quote(&info.autorun.as_deref().map(win_rel).unwrap_or_default());
    let direct_q = sh_quote(&info.executable.as_deref().map(win_rel).unwrap_or_default());
    let compat_q = sh_quote(if info.win_compat.is_empty() { "win10" } else { &info.win_compat });

    format!(
        r#"#!/usr/bin/env bash
set -euo pipefail

# Cross-platform portable game launcher generated by Mr. Ripper.
# Usage: ./play.sh [--install | --menu | --winecfg | --fullscreen | --res WxH | --no-video | --reset]

DIR="$(cd "$(dirname "$0")" && pwd)"
TITLE={title_q}
SLUG={slug_q}
DESKTOP_FILE={safe_desktop_q}
VOLUME_LABEL={label_q}
ISO_FILE={iso_q}
DISC_INSTALLER={installer_q}
DISC_AUTORUN={autorun_q}
DISC_DIRECT={direct_q}
WIN_COMPAT={compat_q}

notify_err() {{
  echo "$1" >&2
  if [ ! -t 1 ]; then
    if command -v zenity >/dev/null 2>&1; then
      zenity --error --title="$TITLE" --text="$1" 2>/dev/null || true
    elif command -v kdialog >/dev/null 2>&1; then
      kdialog --error "$1" --title "$TITLE" 2>/dev/null || true
    fi
  fi
}}

WINE_BIN="${{WINE:-}}"
if [ -z "$WINE_BIN" ]; then
  if command -v wine >/dev/null 2>&1; then
    WINE_BIN="$(command -v wine)"
  elif command -v wine64 >/dev/null 2>&1; then
    WINE_BIN="$(command -v wine64)"
  else
    notify_err "Wine is required to run $TITLE on Linux. Install it with: sudo apt install wine"
    exit 1
  fi
fi

# Keep the .desktop icon path valid even after this folder is moved.
if [ -f "$DIR/$DESKTOP_FILE" ] && [ -w "$DIR/$DESKTOP_FILE" ]; then
  # To sed, & stands for what was there before.
  ICON_DIR="$(printf '%s' "$DIR" | sed 's/[\\&|]/\\&/g')"
  if [ -f "$DIR/icon.png" ]; then
    sed -i "s|^Icon=.*|Icon=$ICON_DIR/icon.png|" "$DIR/$DESKTOP_FILE" 2>/dev/null || true
  elif [ -f "$DIR/icon.ico" ]; then
    sed -i "s|^Icon=.*|Icon=$ICON_DIR/icon.ico|" "$DIR/$DESKTOP_FILE" 2>/dev/null || true
  fi
fi

# Store the Wine prefix inside this game folder when on a POSIX filesystem so moving the
# folder carries the installed game and save data with it. Fall back to ~/.local/share on
# FAT32/exFAT/NTFS drives that do not support Wine's dosdevices symlinks.
PORTABLE_OK=0
if [ -w "$DIR" ]; then
  if ln -s ".mrr-test" "$DIR/.mrr-symlink-check" 2>/dev/null; then
    rm -f "$DIR/.mrr-symlink-check"
    PORTABLE_OK=1
  fi
fi

if [ "$PORTABLE_OK" -eq 1 ]; then
  DATA_ROOT="$DIR/.wine-prefix"
  export WINEPREFIX="$DATA_ROOT"
else
  DATA_ROOT="${{XDG_DATA_HOME:-$HOME/.local/share}}/mr-ripper/games/$SLUG"
  export WINEPREFIX="$DATA_ROOT/prefix"
fi
export WINEDEBUG="${{WINEDEBUG:--all}}"
LAUNCH_RECORD="$DATA_ROOT/mrr_launch_rel.txt"
mkdir -p "$DATA_ROOT"

MODE="play"
VIRTUAL_DESKTOP=0
DESKTOP_RES="800x600"
DISABLE_QUARTZ=0
# Keep installers from adding menu entries and icons to the host desktop.
export WINEDLLOVERRIDES="${{WINEDLLOVERRIDES:+$WINEDLLOVERRIDES;}}winemenubuilder.exe=d"
if [ "$WIN_COMPAT" = "win98" ] || [ "$WIN_COMPAT" = "winxp" ]; then
  VIRTUAL_DESKTOP=1
  # Prevent Mesa DRI3 / XWayland render-buffer failures (black screen on legacy DirectDraw/D3D).
  export LIBGL_DRI3_DISABLE="${{LIBGL_DRI3_DISABLE:-1}}"
fi

while [ $# -gt 0 ]; do
  case "$1" in
    --install|--setup) MODE="install" ;;
    --menu|--autorun) MODE="menu" ;;
    --winecfg) MODE="winecfg" ;;
    --fullscreen) VIRTUAL_DESKTOP=0 ;;
    --windowed) VIRTUAL_DESKTOP=1 ;;
    --res)
      shift
      [ $# -gt 0 ] && DESKTOP_RES="$1"
      VIRTUAL_DESKTOP=1
      ;;
    --with-video) DISABLE_QUARTZ=0 ;;
    --no-video) DISABLE_QUARTZ=1 ;;
    --reset) rm -f "$LAUNCH_RECORD"; MODE="install" ;;
    -h|--help)
      echo "Usage: $0 [--install | --menu | --winecfg | --fullscreen | --res WxH | --no-video | --reset]"
      exit 0
      ;;
  esac
  shift
done

MOUNT_KIND=""
LOOP_DEV=""
MOUNT_POINT=""
CD_ROOT=""

cleanup() {{
  if [ "$MOUNT_KIND" = "udisks" ] && [ -n "$LOOP_DEV" ]; then
    udisksctl unmount -b "$LOOP_DEV" >/dev/null 2>&1 || true
    udisksctl loop-delete -b "$LOOP_DEV" >/dev/null 2>&1 || true
  elif [ "$MOUNT_KIND" = "fuseiso" ] && [ -n "$MOUNT_POINT" ]; then
    fusermount -u "$MOUNT_POINT" >/dev/null 2>&1 || umount "$MOUNT_POINT" >/dev/null 2>&1 || true
    rmdir "$MOUNT_POINT" >/dev/null 2>&1 || true
  fi
}}
trap cleanup EXIT

prepare_disc() {{
  # Use disc/ only if it actually contains non-empty files; otherwise mount the ISO directly.
  if [ -d "$DIR/disc" ] && [ -n "$(find "$DIR/disc" -type f -size +0c -print -quit 2>/dev/null)" ]; then
    CD_ROOT="$DIR/disc"
    return 0
  fi
  if [ -n "$ISO_FILE" ] && [ -s "$DIR/$ISO_FILE" ]; then
    if command -v udisksctl >/dev/null 2>&1; then
      local loop_out mount_out
      if loop_out="$(udisksctl loop-setup -r -f "$DIR/$ISO_FILE" 2>/dev/null)"; then
        LOOP_DEV="$(echo "$loop_out" | sed -n 's/.* as \(\/dev\/loop[0-9]*\).*/\1/p')"
        if [ -n "$LOOP_DEV" ]; then
          if mount_out="$(udisksctl mount -b "$LOOP_DEV" 2>/dev/null)"; then
            MOUNT_POINT="$(echo "$mount_out" | sed -n 's/.* at \(.*\)$/\1/p' | sed 's/\.$//')"
            if [ -n "$MOUNT_POINT" ] && [ -d "$MOUNT_POINT" ]; then
              MOUNT_KIND="udisks"
              CD_ROOT="$MOUNT_POINT"
              return 0
            fi
          fi
          udisksctl loop-delete -b "$LOOP_DEV" >/dev/null 2>&1 || true
          LOOP_DEV=""
        fi
      fi
    fi
    if command -v fuseiso >/dev/null 2>&1; then
      MOUNT_POINT="$DATA_ROOT/mnt"
      mkdir -p "$MOUNT_POINT"
      if fuseiso -p "$DIR/$ISO_FILE" "$MOUNT_POINT" 2>/dev/null; then
        MOUNT_KIND="fuseiso"
        CD_ROOT="$MOUNT_POINT"
        return 0
      fi
    fi
    notify_err "Could not mount $ISO_FILE. Install fuseiso (sudo apt install fuseiso) or re-rip as a Playable bundle."
    exit 1
  fi
  notify_err "Neither disc/ nor $ISO_FILE was found in $DIR."
  exit 1
}}

setup_prefix() {{
  local first_init=0
  if [ ! -d "$WINEPREFIX/drive_c" ]; then
    first_init=1
    WINEDLLOVERRIDES="mscoree,mshtml=" "$WINE_BIN" wineboot -u >/dev/null 2>&1 || true
  fi
  mkdir -p "$WINEPREFIX/dosdevices"
  ln -sfn "$CD_ROOT" "$WINEPREFIX/dosdevices/d:"
  rm -f "$WINEPREFIX/dosdevices/d::"
  if [ -n "$ISO_FILE" ] && [ -s "$DIR/$ISO_FILE" ]; then
    ln -sfn "$DIR/$ISO_FILE" "$WINEPREFIX/dosdevices/d::"
  fi
  # Set D: as a CD-ROM drive and store the exact disc volume label for CD checks.
  if [ -n "$VOLUME_LABEL" ] && [ -w "$CD_ROOT" ] && [ ! -f "$CD_ROOT/.windows-label" ]; then
    printf '%s\n' "$VOLUME_LABEL" > "$CD_ROOT/.windows-label" 2>/dev/null || true
  fi
  "$WINE_BIN" reg add 'HKLM\Software\Wine\Drives' /v 'd:' /t REG_SZ /d 'cdrom' /f >/dev/null 2>&1 || true
  if [ "$first_init" -eq 1 ]; then
    if [ -n "$WIN_COMPAT" ]; then
      "$WINE_BIN" reg add 'HKCU\Software\Wine' /v 'Version' /t REG_SZ /d "$WIN_COMPAT" /f >/dev/null 2>&1 || true
    fi
    WINEDLLOVERRIDES="mscoree,mshtml=" "$WINE_BIN" wineboot -r >/dev/null 2>&1 || true
  fi
}}

list_user_exes() {{
  find "$WINEPREFIX/drive_c" \
    -path "$WINEPREFIX/drive_c/windows" -prune -o \
    -path "$WINEPREFIX/drive_c/Program Files/Internet Explorer" -prune -o \
    -path "$WINEPREFIX/drive_c/Program Files (x86)/Internet Explorer" -prune -o \
    -path "$WINEPREFIX/drive_c/Program Files/Windows Media Player" -prune -o \
    -path "$WINEPREFIX/drive_c/Program Files (x86)/Windows Media Player" -prune -o \
    -path "$WINEPREFIX/drive_c/Program Files/Common Files" -prune -o \
    -path "$WINEPREFIX/drive_c/Program Files (x86)/Common Files" -prune -o \
    -type f -iname '*.exe' -print 2>/dev/null | sort
}}

squash() {{
  printf '%s' "$1" | tr '[:upper:]' '[:lower:]' | tr -cd '[:alnum:]'
}}

# The installer's own shortcuts say which program is the game. The largest one can be a level
# editor or a 3D helper.
pick_from_shortcuts() {{
  local title link name target rel exe score best="" best_score=0
  title="$(squash "$TITLE")"
  while IFS= read -r link; do
    name="$(squash "$(basename "${{link%.*}}")")"
    case "$name" in
      *unins*|*setup*|*config*|*readme*|*editor*|*safemode*|*stats*|*server*|*regist*|*help*|*manual*) continue ;;
    esac
    target="$(LC_ALL=C grep -aoiE 'C:\\[^[:cntrl:]"]*\.exe' "$link" 2>/dev/null | head -n 1 || true)"
    [ -n "$target" ] || continue
    rel="${{target:3}}"
    rel="${{rel//\\//}}"
    case "${{rel,,}}" in windows/*) continue ;; esac
    exe="$(cd "$WINEPREFIX/drive_c" && find . -type f -ipath "./$(printf '%s' "$rel" | sed 's/[][*?]/\\&/g')" -print -quit 2>/dev/null || true)"
    [ -n "$exe" ] || continue
    score=100
    if [ "$name" = "$title" ]; then
      score=1000
    elif [[ "$name" == *"$title"* || "$title" == *"$name"* ]]; then
      score=500
    fi
    # "Play Game" rather than "Play Game on some online service".
    score=$((score - ${{#name}}))
    if [ "$score" -gt "$best_score" ]; then
      best="${{exe#./}}"
      best_score="$score"
    fi
  done < <(find "$WINEPREFIX/drive_c/ProgramData" "$WINEPREFIX/drive_c/users" -type f -iname '*.lnk' 2>/dev/null)
  [ -n "$best" ] && printf '%s\n' "$best"
}}

pick_game_exe() {{
  local before_file="$1"
  local after_file="$2"
  local diff_exes
  if pick_from_shortcuts; then
    return 0
  fi
  diff_exes="$(comm -13 "$before_file" "$after_file" | grep -viE '(unins|setup\.exe|install|dxsetup|vcredist|directx|config\.exe|register|readme|acrobat|ar405|editor|unrealed|stats|server)' || true)"
  if [ -z "$diff_exes" ]; then
    diff_exes="$(comm -13 "$before_file" "$after_file" | grep -viE '(unins|dxsetup|vcredist)' || true)"
  fi
  if [ -n "$diff_exes" ]; then
    local best="" best_size=0 sz
    while IFS= read -r candidate; do
      [ -f "$candidate" ] || continue
      sz="$(stat -c%s "$candidate" 2>/dev/null || echo 0)"
      if [ "$sz" -gt "$best_size" ]; then
        best="$candidate"
        best_size="$sz"
      fi
    done <<< "$diff_exes"
    if [ -n "$best" ]; then
      printf '%s\n' "${{best#$WINEPREFIX/drive_c/}}"
      return 0
    fi
  fi
  return 1
}}

run_disc_entry() {{
  local rel="$1"
  local target="D:\\$rel"
  local unix_rel="${{rel//\\//}}"
  local workdir="$CD_ROOT/$(dirname "$unix_rel")"
  [ -d "$workdir" ] || workdir="$CD_ROOT"
  (cd "$workdir" && "$WINE_BIN" "$target")
}}

run_installed() {{
  local rel_exe="$1"
  local exe="$WINEPREFIX/drive_c/$rel_exe"
  local win_exe="C:\\${{rel_exe//\//\\}}"
  local workdir
  workdir="$(dirname "$exe")"
  # SafeDisc checks for bad sectors through a kernel driver, which no disc image or Wine offers.
  if LC_ALL=C grep -aqF 'BoG_ *90.0&!!  Yy>' "$exe"; then
    notify_err "$TITLE has SafeDisc copy protection. Its disc check cannot work from a disc image or in Wine, so the original program will not start."
    exit 1
  fi
  # Games that play video through the Windows Media Player 6.4 control stop at a black screen without it.
  if [ ! -f "$WINEPREFIX/drive_c/windows/syswow64/msdxm.ocx" ] && [ ! -f "$WINEPREFIX/drive_c/windows/system32/msdxm.ocx" ] &&
    LC_ALL=C grep -aqP '\x12\xF3\xD6\x22\xF6\xB0\xD0\x11\x94\xAB\x00\x80\xC7\x4C\x7E\x95' "$exe"; then
    if command -v winetricks >/dev/null 2>&1; then
      echo "Installing the Windows Media Player control this game needs..."
      WINE="$WINE_BIN" winetricks -q msdxmocx >/dev/null 2>&1 || echo "winetricks could not install msdxmocx; videos may stay black." >&2
    else
      echo "This game's videos need winetricks (msdxmocx); without it the game may stop at a black screen." >&2
    fi
  fi
  local overrides="${{WINEDLLOVERRIDES:-}}"
  if [ "$DISABLE_QUARTZ" -eq 1 ]; then
    overrides="${{overrides:+${{overrides}};}}quartz=d"
  fi
  if [ "$VIRTUAL_DESKTOP" -eq 1 ]; then
    (cd "$workdir" && WINEDLLOVERRIDES="$overrides" "$WINE_BIN" explorer "/desktop=$SLUG,$DESKTOP_RES" "$win_exe")
  else
    (cd "$workdir" && WINEDLLOVERRIDES="$overrides" "$WINE_BIN" "$win_exe")
  fi
}}

prepare_disc
setup_prefix

if [ "$MODE" = "winecfg" ]; then
  exec "$WINE_BIN" winecfg
fi

if [ "$MODE" = "menu" ] && [ -n "$DISC_AUTORUN" ]; then
  run_disc_entry "$DISC_AUTORUN"
  exit $?
fi

if [ "$MODE" = "play" ] && [ -f "$LAUNCH_RECORD" ]; then
  SAVED_REL="$(cat "$LAUNCH_RECORD")"
  if [ -n "$SAVED_REL" ] && [ -f "$WINEPREFIX/drive_c/$SAVED_REL" ]; then
    run_installed "$SAVED_REL"
    exit $?
  fi
fi

# Direct-run portable disc game (no installer).
if [ "$MODE" = "play" ] && [ -z "$DISC_INSTALLER" ] && [ -n "$DISC_DIRECT" ]; then
  run_disc_entry "$DISC_DIRECT"
  exit $?
fi

# First-time setup (or --install): run installer / autorun and detect the installed game binary.
BEFORE="$(mktemp)"
AFTER="$(mktemp)"
list_user_exes > "$BEFORE"

ENTRY="$DISC_INSTALLER"
[ -n "$ENTRY" ] || ENTRY="$DISC_AUTORUN"
[ -n "$ENTRY" ] || ENTRY="$DISC_DIRECT"
if [ -z "$ENTRY" ]; then
  rm -f "$BEFORE" "$AFTER"
  notify_err "No installer or game executable was detected on this disc. Files are available in $CD_ROOT."
  exit 1
fi

run_disc_entry "$ENTRY" || true
# Wait briefly for InstallShield / background installer helpers to finish.
for ws in "$(command -v wineserver 2>/dev/null || true)" /usr/lib/x86_64-linux-gnu/wine/wineserver /usr/lib/wine/wineserver; do
  if [ -n "$ws" ] && [ -x "$ws" ]; then
    "$ws" -w 2>/dev/null || true
    break
  fi
done

list_user_exes > "$AFTER"
if FOUND_REL="$(pick_game_exe "$BEFORE" "$AFTER")"; then
  printf '%s\n' "$FOUND_REL" > "$LAUNCH_RECORD"
  rm -f "$BEFORE" "$AFTER"
  echo "Detected installed game: $FOUND_REL"
  run_installed "$FOUND_REL"
else
  rm -f "$BEFORE" "$AFTER"
fi
"#
    )
}

fn windows_bat() -> String {
    "@echo off\r\n\
     setlocal\r\n\
     powershell.exe -NoProfile -ExecutionPolicy Bypass -File \"%~dp0Play.ps1\" %*\r\n\
     if errorlevel 1 (\r\n\
       echo.\r\n\
       pause\r\n\
     )\r\n"
        .to_owned()
}

fn windows_ps1(title: &str, slug: &str, info: &GameInfo, iso_file: Option<&str>, has_disc_dir: bool) -> String {
    let title_q = ps_quote(title);
    let slug_q = ps_quote(slug);
    let iso_q = ps_quote(iso_file.unwrap_or(""));
    let installer_q = ps_quote(&info.installer.as_deref().map(win_rel).unwrap_or_default());
    let autorun_q = ps_quote(&info.autorun.as_deref().map(win_rel).unwrap_or_default());
    let direct_q = ps_quote(&info.executable.as_deref().map(win_rel).unwrap_or_default());
    let compat_layer = match info.win_compat.as_str() {
        "win98" => "WIN98",
        "winxp" => "WINXPSP3",
        _ => "",
    };
    let compat_q = ps_quote(compat_layer);

    let body = match info.platform {
        GamePlatform::WindowsPc | GamePlatform::Generic => format!(
            r#"param(
    [switch]$Install,
    [switch]$Menu,
    [switch]$Reset
)

$ErrorActionPreference = 'Stop'
$Dir = Split-Path -Parent $MyInvocation.MyCommand.Path
$Title = {title_q}
$Slug = {slug_q}
$IsoFile = {iso_q}
$DiscInstaller = {installer_q}
$DiscAutorun = {autorun_q}
$DiscDirect = {direct_q}
$CompatLayer = {compat_q}

$StateDir = Join-Path $env:LOCALAPPDATA "MrRipper\Games\$Slug"
New-Item -ItemType Directory -Force -Path $StateDir | Out-Null
$LaunchRecord = Join-Path $StateDir "launch.txt"

if ($Reset -and (Test-Path $LaunchRecord)) {{
    Remove-Item $LaunchRecord -Force
    $Install = $true
}}

$IsoPath = if ($IsoFile) {{ Join-Path $Dir $IsoFile }} else {{ $null }}
$MountedByUs = $false
$DiscRoot = $null

function Get-DiscRoot {{
    if ($IsoPath -and (Test-Path -LiteralPath $IsoPath)) {{
        $existing = Get-DiskImage -ImagePath $IsoPath -ErrorAction SilentlyContinue
        if ($existing -and $existing.Attached) {{
            $vol = ($existing | Get-Volume | Select-Object -First 1)
            if ($vol -and $vol.DriveLetter) {{ return "$($vol.DriveLetter):\" }}
        }}
        Write-Host "Mounting $IsoFile..."
        $img = Mount-DiskImage -ImagePath $IsoPath -PassThru
        $script:MountedByUs = $true
        for ($i = 0; $i -lt 20; $i++) {{
            $vol = ($img | Get-Volume | Select-Object -First 1)
            if ($vol -and $vol.DriveLetter) {{ return "$($vol.DriveLetter):\" }}
            Start-Sleep -Milliseconds 250
        }}
    }}
    $fallback = Join-Path $Dir "disc"
    if (Test-Path -LiteralPath $fallback) {{ return $fallback }}
    throw "Could not mount $IsoFile and no disc\ folder was found."
}}

function Get-StartMenuLinks {{
    $roots = @(
        "$env:ProgramData\Microsoft\Windows\Start Menu\Programs",
        "$env:APPDATA\Microsoft\Windows\Start Menu\Programs"
    ) | Where-Object {{ Test-Path $_ }}
    $shell = New-Object -ComObject WScript.Shell
    $map = @{{}}
    foreach ($r in $roots) {{
        Get-ChildItem -Path $r -Recurse -Filter *.lnk -ErrorAction SilentlyContinue | ForEach-Object {{
            try {{
                $target = $shell.CreateShortcut($_.FullName).TargetPath
                if ($target -and $target.ToLower().EndsWith('.exe') -and (Test-Path -LiteralPath $target)) {{
                    $map[$_.FullName] = $target
                }}
            }} catch {{}}
        }}
    }}
    return $map
}}

function Apply-CompatShim([string]$ExePath) {{
    if (-not $CompatLayer) {{ return }}
    $regPath = 'HKCU:\Software\Microsoft\Windows NT\CurrentVersion\AppCompatFlags\Layers'
    New-Item -Path $regPath -Force | Out-Null
    Set-ItemProperty -Path $regPath -Name $ExePath -Value "~ $CompatLayer" -ErrorAction SilentlyContinue
}}

function Start-GameExe([string]$ExePath) {{
    Apply-CompatShim $ExePath
    $wd = Split-Path -Parent $ExePath
    Write-Host "Launching $ExePath"
    $proc = Start-Process -FilePath $ExePath -WorkingDirectory $wd -PassThru
    $proc.WaitForExit()
}}

try {{
    $DiscRoot = Get-DiscRoot
    Write-Host "Disc ready at $DiscRoot"

    if ($Menu -and $DiscAutorun) {{
        $menuPath = Join-Path $DiscRoot $DiscAutorun
        Start-GameExe $menuPath
        exit 0
    }}

    if (-not $Install -and (Test-Path $LaunchRecord)) {{
        $saved = (Get-Content $LaunchRecord -Raw).Trim()
        if ($saved -and (Test-Path -LiteralPath $saved)) {{
            Start-GameExe $saved
            exit 0
        }}
    }}

    if (-not $Install -and -not $DiscInstaller -and $DiscDirect) {{
        $directPath = Join-Path $DiscRoot $DiscDirect
        Start-GameExe $directPath
        exit 0
    }}

    $entry = if ($DiscInstaller) {{ $DiscInstaller }} elseif ($DiscAutorun) {{ $DiscAutorun }} else {{ $DiscDirect }}
    if (-not $entry) {{
        throw "No installer or executable was detected on this disc. Browse $DiscRoot manually."
    }}
    $entryPath = Join-Path $DiscRoot $entry
    $beforeLinks = Get-StartMenuLinks

    Write-Host "Running setup: $entryPath"
    $wd = Split-Path -Parent $entryPath
    $setup = Start-Process -FilePath $entryPath -WorkingDirectory $wd -PassThru
    $setup.WaitForExit()
    Start-Sleep -Seconds 2

    $afterLinks = Get-StartMenuLinks
    $candidates = @()
    foreach ($k in $afterLinks.Keys) {{
        if (-not $beforeLinks.ContainsKey($k)) {{
            $target = $afterLinks[$k]
            $name = [IO.Path]::GetFileNameWithoutExtension($k)
            if ("$name $target" -notmatch '(?i)(unins|setup\.exe|dxsetup|readme|config\.exe|register|editor|safe mode|stats|server)') {{
                # The shortcut named like the game is the game; the largest program may be an editor.
                $plain = $name.ToLower() -replace '[^a-z0-9]', ''
                $wanted = $Title.ToLower() -replace '[^a-z0-9]', ''
                $score = 100
                if ($plain -eq $wanted) {{ $score = 1000 }}
                elseif ($plain -and $wanted -and ($plain.Contains($wanted) -or $wanted.Contains($plain))) {{ $score = 500 }}
                $candidates += [pscustomobject]@{{ Path = $target; Score = $score - $plain.Length }}
            }}
        }}
    }}
    if ($candidates.Count -gt 0) {{
        $best = ($candidates | Sort-Object Score -Descending | Select-Object -First 1).Path
        Set-Content -Path $LaunchRecord -Value $best -NoNewline
        Write-Host "Detected installed game: $best"
        Start-GameExe $best
    }} else {{
        Write-Host "Setup finished. If the game was installed, run Play.bat again or launch it from the Start Menu while the ISO is mounted."
    }}
}} finally {{
    if ($MountedByUs -and $IsoPath) {{
        Write-Host "Dismounting $IsoFile..."
        Dismount-DiskImage -ImagePath $IsoPath -ErrorAction SilentlyContinue | Out-Null
    }}
}}
"#
        ),
        GamePlatform::DosPc => {
            let _ = has_disc_dir;
            format!(
                r#"$ErrorActionPreference = 'Stop'
$Title = {title_q}
$Dir = Split-Path -Parent $MyInvocation.MyCommand.Path
New-Item -ItemType Directory -Force -Path (Join-Path $Dir "dos-drive") | Out-Null
$candidates = @(
    "dosbox-x.exe", "dosbox.exe",
    "$env:ProgramFiles\DOSBox-0.74-3\DOSBox.exe",
    "${{env:ProgramFiles(x86)}}\DOSBox-0.74-3\DOSBox.exe",
    "C:\DOSBox-X\dosbox-x.exe"
)
foreach ($c in $candidates) {{
    $cmd = Get-Command $c -ErrorAction SilentlyContinue
    if ($cmd) {{
        Set-Location $Dir
        & $cmd.Source -conf (Join-Path $Dir "dosbox.conf")
        exit $LASTEXITCODE
    }}
    if (Test-Path $c) {{
        Set-Location $Dir
        & $c -conf (Join-Path $Dir "dosbox.conf")
        exit $LASTEXITCODE
    }}
}}
throw "DOSBox is required to play $Title. Install it with: winget install DOSBox.DOSBox"
"#
            )
        }
        _ => {
            let emu = match info.platform {
                GamePlatform::PlayStation => "duckstation-qt-x64-ReleaseLTCG.exe",
                GamePlatform::PlayStation2 => "pcsx2-qt.exe",
                GamePlatform::Psp => "PPSSPPWindows64.exe",
                GamePlatform::GameCube | GamePlatform::Wii => "Dolphin.exe",
                _ => "retroarch.exe",
            };
            format!(
                r#"$ErrorActionPreference = 'Stop'
$Title = {title_q}
$Dir = Split-Path -Parent $MyInvocation.MyCommand.Path
$IsoPath = Join-Path $Dir {iso_q}
foreach ($bin in @('{emu}', 'retroarch.exe')) {{
    $cmd = Get-Command $bin -ErrorAction SilentlyContinue
    if ($cmd) {{
        & $cmd.Source $IsoPath
        exit $LASTEXITCODE
    }}
}}
throw "Install an emulator ({emu} or RetroArch) to play $Title. Disc image: $IsoPath"
"#
            )
        }
    };
    body.replace('\n', "\r\n")
}

fn readme_text(title: &str, info: &GameInfo, iso_file: Option<&str>, has_disc_dir: bool) -> String {
    let iso_line = iso_file.map(|f| format!("- {f}: full disc image")).unwrap_or_default();
    let disc_line = if has_disc_dir { "- disc/: extracted disc files (used on Linux without needing root mount)\n" } else { "" };
    format!(
        "{title}\n\
         {}\n\n\
         Platform: {}\n\
         Volume label: {}\n\n\
         Files in this folder:\n\
         {iso_line}\n\
         {disc_line}\
         - Play.bat / Play.ps1: Windows launcher (mounts the ISO as a virtual CD drive and runs/installs the game)\n\
         - play.sh / {safe}.desktop: Linux launcher ({hint})\n\
         - game.json: game metadata used by both launchers\n\n\
         How to play on Windows:\n\
           Double-click Play.bat. On the first run it mounts the ISO and runs setup;\n\
           on later runs it mounts the ISO and launches the game directly.\n\
           Options: Play.bat -Install  |  Play.bat -Menu  |  Play.bat -Reset\n\n\
         How to play on Linux:\n\
           Run ./play.sh (or double-click {safe}.desktop). On POSIX drives the Wine prefix\n\
           lives inside this folder (.wine-prefix), so moving the folder keeps your install\n\
           and saves working automatically. Legacy Win9x/XP games launch in a virtual desktop\n\
           window to avoid black screens.\n\
           Options: ./play.sh --install | --menu | --fullscreen | --res 1024x768 | --no-video | --winecfg | --reset\n\n\
         Note on older CD-ROM games:\n\
           Some early-2000s Windows games use legacy disc checks (such as SafeDisc/SecuROM) that\n\
           modern Windows 10/11 and Wine do not support out of the box. If the game installs but\n\
           asks for the original CD when launching, check PCGamingWiki for community compatibility\n\
           patches for this title.\n",
        "=".repeat(title.len().max(4)),
        info.platform.label(),
        info.volume_label,
        safe = sanitize_component(title),
        hint = info.platform.runtime_hint(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use mrr_core::{DirEntry, Extent, ReadSeek};
    use std::io::Cursor;

    struct FakeDisc {
        label: String,
        files: BTreeMap<String, Vec<u8>>,
    }

    impl FakeDisc {
        fn new(label: &str) -> Self {
            Self { label: label.into(), files: BTreeMap::new() }
        }
        fn file(mut self, path: &str, data: impl AsRef<[u8]>) -> Self {
            self.files.insert(path.to_owned(), data.as_ref().to_vec());
            self
        }
    }

    impl DiscFs for FakeDisc {
        fn volume_label(&self) -> String {
            self.label.clone()
        }
        fn list(&mut self, dir: &str) -> Result<Vec<DirEntry>> {
            let prefix = if dir.is_empty() { String::new() } else { format!("{dir}/") };
            let mut entries = BTreeMap::new();
            for (path, data) in &self.files {
                let Some(rest) = path.strip_prefix(&prefix) else { continue };
                match rest.split_once('/') {
                    Some((child, _)) => {
                        entries.entry(child.to_owned()).or_insert(DirEntry { name: child.to_owned(), is_dir: true, size: 0 });
                    }
                    None => {
                        entries.insert(rest.to_owned(), DirEntry { name: rest.to_owned(), is_dir: false, size: data.len() as u64 });
                    }
                }
            }
            Ok(entries.into_values().collect())
        }
        fn size(&mut self, path: &str) -> Result<u64> {
            self.files
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(path))
                .map(|(_, v)| v.len() as u64)
                .ok_or_else(|| Error::NotFound(path.into()))
        }
        fn open(&mut self, path: &str) -> Result<Box<dyn ReadSeek>> {
            self.files
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(path))
                .map(|(_, v)| Box::new(Cursor::new(v.clone())) as Box<dyn ReadSeek>)
                .ok_or_else(|| Error::NotFound(path.into()))
        }
        fn extents(&mut self, _: &str) -> Result<Option<Vec<Extent>>> {
            Ok(None)
        }
    }

    fn fake_pe() -> Vec<u8> {
        let mut buf = vec![0u8; 128];
        buf[0..2].copy_from_slice(b"MZ");
        buf[60..64].copy_from_slice(&64u32.to_le_bytes());
        buf[64..68].copy_from_slice(b"PE\0\0");
        buf
    }

    #[test]
    fn unreadable_sectors_are_listed_as_ranges() {
        assert_eq!(sector_ranges(&[811, 812, 854, 10_160]), "811 812\n854 854\n10160 10160\n");
        assert_eq!(sector_ranges(&[]), "");
    }

    #[test]
    fn detects_lego_island_2_style_windows_disc() {
        let mut disc = FakeDisc::new("LEGO Island 2")
            .file("autorun.inf", "[Autorun]\r\nicon=LEGO Island 2.ico\r\nopen=browse.exe\r\n")
            .file("browse.exe", fake_pe())
            .file("lego island 2.ico", b"ico")
            .file("directx8/dxsetup.exe", fake_pe())
            .file("lego island 2/setup.exe", fake_pe())
            .file("lego island 2/setup.ini", "[Startup]\r\nAppName=LEGO Island 2\r\n")
            .file("lego island 2/data1.cab", b"cab");

        let found = detect(&mut disc, false).expect("should detect game disc");
        assert_eq!(found.title, "LEGO Island 2");
        assert_eq!(found.info.platform, GamePlatform::WindowsPc);
        assert_eq!(found.info.autorun.as_deref(), Some("browse.exe"));
        assert_eq!(found.info.installer.as_deref(), Some("lego island 2/setup.exe"));
        assert_eq!(found.info.icon.as_deref(), Some("lego island 2.ico"));
        assert_eq!(found.info.win_compat, "win98");
        assert_eq!(found.info.files, 7);
    }

    #[test]
    fn the_icon_may_be_inside_a_program() {
        let icon = |line: &str| {
            let mut disc = FakeDisc::new("FORD")
                .file("autorun.inf", format!("[autorun]\r\nopen=ford.exe\r\n{line}\r\n"))
                .file("FORD.EXE", fake_pe())
                .file("intro.bik", b"video")
                .file("other.ico", b"icon");
            let info = detect(&mut disc, false).unwrap().info;
            (info.icon.unwrap(), info.icon_index, icon_index(&mut disc))
        };
        assert_eq!(icon("ICON=ford.exe"), ("FORD.EXE".into(), 0, 0));
        assert_eq!(icon("icon = \"ford.exe\", 3"), ("FORD.EXE".into(), 3, 3));
        assert_eq!(icon("icon=ford.exe,-101"), ("FORD.EXE".into(), -101, -101));
        assert_eq!(icon("icon=missing.exe,4"), ("other.ico".into(), 0, 4));
    }

    #[test]
    fn detects_ps2_and_ignores_plain_data_disc() {
        let mut ps2 = FakeDisc::new("SLUS_20001")
            .file("SYSTEM.CNF", "BOOT2 = cdrom0:\\SLUS_200.01;1\r\nVER = 1.00\r\n");
        let found = detect(&mut ps2, false).expect("should detect ps2");
        assert_eq!(found.info.platform, GamePlatform::PlayStation2);

        let mut photos = FakeDisc::new("PHOTOS_2004").file("IMG_0001.JPG", b"jpeg");
        assert!(detect(&mut photos, false).is_none());
    }

    #[test]
    fn driver_and_software_discs_are_not_games() {
        let mut driver = FakeDisc::new("HP_DRIVERS")
            .file("autorun.inf", "[Autorun]\r\nopen=setup.exe\r\n")
            .file("setup.exe", fake_pe())
            .file("drivers/hpprint.inf", "[Version]")
            .file("drivers/hpprint.cat", b"cat")
            .file("data1.cab", b"cab");
        assert!(detect(&mut driver, false).is_none());

        // An installer with nothing that games ship is software, not a game.
        let mut office = FakeDisc::new("OFFICE")
            .file("autorun.inf", "[Autorun]\r\nopen=setup.exe\r\n")
            .file("setup.exe", fake_pe())
            .file("setup.ini", "[Startup]\r\nAppName=Office Suite\r\n")
            .file("office.msi", b"msi");
        assert!(detect(&mut office, false).is_none());

        // A lone DOS tool is not a DOS game.
        let mut mz = vec![0u8; 64];
        mz[0..2].copy_from_slice(b"MZ");
        let mut tool = FakeDisc::new("FIRMWARE").file("flash.exe", mz);
        assert!(detect(&mut tool, false).is_none());
    }

    #[test]
    fn counts_files_below_the_detection_depth() {
        let mut disc = FakeDisc::new("DEEP")
            .file("setup.exe", fake_pe())
            .file("movies/intro.bik", b"bik")
            .file("data/levels/world1/zone/a/b.dat", b"x")
            .file("data/levels/world1/zone/a/c.dat", b"x");
        let found = detect(&mut disc, false).expect("should detect game disc");
        assert_eq!(found.info.files, 4);
    }

    #[test]
    fn detects_gamecube_and_wii_headers() {
        let mut header = vec![0u8; 0x400];
        header[0..6].copy_from_slice(b"GALE01");
        header[0x1C..0x20].copy_from_slice(&0xC233_9F3Du32.to_be_bytes());
        header[0x20..0x30].copy_from_slice(b"Some Cube Game\0\0");
        let found = detect_nintendo(&header).expect("gamecube");
        assert_eq!(found.info.platform, GamePlatform::GameCube);
        assert_eq!(found.title, "Some Cube Game");
        assert_eq!(found.info.volume_label, "GALE01");

        let mut wii = vec![0u8; 0x400];
        wii[0x18..0x1C].copy_from_slice(&0x5D1C_9EA3u32.to_be_bytes());
        assert_eq!(detect_nintendo(&wii).unwrap().info.platform, GamePlatform::Wii);
        assert!(detect_nintendo(&[0u8; 0x400]).is_none());
    }

    #[test]
    fn powershell_finds_no_end_of_a_quoted_name_in_it() {
        // How PowerShell reads a text in single quotes: any of these ends it, unless there are two in a row.
        fn read(text: &str) -> (String, String) {
            let quote = |c: char| "'\u{2018}\u{2019}\u{201A}\u{201B}".contains(c);
            let mut chars = text.chars().skip(1).peekable();
            let mut out = String::new();
            while let Some(c) = chars.next() {
                if quote(c) && chars.next_if(|c| quote(*c)).is_none() {
                    break;
                }
                out.push(c);
            }
            (out, chars.collect())
        }
        for name in ["Kid\u{2019}s Game", "a\u{2018}; calc; \u{201B}b", "it's", "\u{201A}'\u{2019}", "plain"] {
            assert_eq!(read(&ps_quote(name)), (name.to_owned(), String::new()));
        }
    }

    #[cfg(unix)]
    #[test]
    fn play_sh_finds_the_icon_in_a_folder_with_signs_in_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Cops & Robbers [2] $HOME `x`");
        std::fs::create_dir(&folder).unwrap();
        let info = GameInfo { platform: GamePlatform::WindowsPc, installer: Some("Setup.exe".into()), ..Default::default() };
        write_bundle(&folder, "Cops & Robbers", &info, None, true, Some("icon.png")).unwrap();
        std::fs::write(folder.join("icon.png"), "x").unwrap();
        let moved = dir.path().join("New | Home & Away");
        std::fs::rename(&folder, &moved).unwrap();
        // It stops when it finds no disc, which is after this.
        let run = std::process::Command::new("bash").arg(moved.join("play.sh")).env("WINE", "true").stdin(std::process::Stdio::null()).stdout(std::fs::File::open("/dev/null").unwrap()).env("PATH", no_dialogs(dir.path())).output().unwrap();
        assert!(!run.status.success());
        let entry = std::fs::read_to_string(moved.join("Cops & Robbers.desktop")).unwrap();
        assert!(entry.contains(&format!("\nIcon={}/icon.png\n", moved.display())), "{entry}");
    }

    /// The system's programs, without the ones that would open a window.
    #[cfg(unix)]
    fn no_dialogs(dir: &Path) -> String {
        for name in ["zenity", "kdialog"] {
            let path = dir.join(name);
            std::fs::write(&path, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        }
        format!("{}:{}", dir.display(), std::env::var("PATH").unwrap_or_default())
    }

    #[test]
    fn disc_names_are_quoted_in_every_launcher() {
        let evil = "Bad $(touch /tmp/pwned) `id` \"Game\"\nExec=evil";
        for platform in [GamePlatform::DosPc, GamePlatform::PlayStation2, GamePlatform::WindowsPc] {
            let dir = std::env::temp_dir().join(format!("mrr-game-quote-test-{}-{platform:?}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let info = GameInfo { platform, volume_label: evil.into(), executable: Some("game.exe".into()), ..Default::default() };
            write_bundle(&dir, evil, &info, Some("x.iso"), false, None).unwrap();
            let sh = std::fs::read_to_string(dir.join("play.sh")).unwrap();
            // Every occurrence sits inside a single-quoted assignment, never in double quotes.
            for line in sh.lines().filter(|l| l.contains("$(touch")) {
                let var = line.split_once("='").map(|(v, _)| v).unwrap_or("");
                assert!(!var.is_empty() && var.bytes().all(|b| b.is_ascii_uppercase() || b == b'_'), "unquoted in play.sh: {line}");
            }
            #[cfg(unix)]
            {
                let parsed = std::process::Command::new("bash").arg("-n").arg(dir.join("play.sh")).status();
                assert!(parsed.is_ok_and(|s| s.success()), "play.sh does not parse");
            }
            let ps1 = std::fs::read_to_string(dir.join("Play.ps1")).unwrap();
            assert!(ps1.starts_with('\u{feff}'));
            for line in ps1.lines().filter(|l| l.contains("$(touch")) {
                assert!(line.starts_with("$Title = '"), "unquoted in Play.ps1: {line}");
            }
            let desktop = std::fs::read_dir(&dir).unwrap().flatten().find(|e| e.path().extension().is_some_and(|x| x == "desktop")).unwrap();
            let desktop = std::fs::read_to_string(desktop.path()).unwrap();
            assert_eq!(desktop.lines().filter(|l| l.starts_with("Exec=")).count(), 1);
            if platform == GamePlatform::DosPc {
                let conf = std::fs::read_to_string(dir.join("dosbox.conf")).unwrap();
                assert!(!conf.contains("Exec=evil\r\n") || conf.lines().all(|l| !l.starts_with("Exec=")));
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn writes_cross_platform_bundle() {
        let dir = std::env::temp_dir().join(format!("mrr-game-bundle-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let info = GameInfo {
            platform: GamePlatform::WindowsPc,
            volume_label: "LEGO Island 2".into(),
            autorun: Some("browse.exe".into()),
            installer: Some("lego island 2/setup.exe".into()),
            icon: Some("lego island 2.ico".into()),
            win_compat: "win98".into(),
            files: 30,
            ..Default::default()
        };
        let files = write_bundle(&dir, "LEGO Island 2", &info, Some("LEGO Island 2.iso"), true, Some("icon.png")).unwrap();
        assert!(files.iter().any(|(p, _)| p.ends_with("play.sh")));
        assert!(files.iter().any(|(p, _)| p.ends_with("Play.bat")));
        assert!(files.iter().any(|(p, _)| p.ends_with("Play.ps1")));
        assert!(files.iter().any(|(p, _)| p.ends_with("game.json")));
        assert!(files.iter().any(|(p, _)| p.ends_with("LEGO Island 2.desktop")));

        let sh = std::fs::read_to_string(dir.join("play.sh")).unwrap();
        assert!(sh.contains("LEGO Island 2"));
        assert!(sh.contains("lego island 2\\setup.exe"));
        assert!(sh.contains("WIN_COMPAT='win98'"));

        let ps1 = std::fs::read_to_string(dir.join("Play.ps1")).unwrap();
        assert!(ps1.contains("Mount-DiskImage"));
        assert!(ps1.contains("WIN98"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn helpers_on_the_disc_are_not_the_game() {
        let files = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        let racers = files(&["AR_KEYRUN.EXE", "SETUP.EXE", "_ISDEL.EXE", "clokspl.exe"]);
        assert_eq!(find_direct_executable(&racers, Some("AR_KEYRUN.EXE"), Some("SETUP.EXE")), None);
        let ut = files(&["Setup.exe", "GameSpy/AphexInstallFull10b7.EXE", "System/UnrealTournament.exe"]);
        assert_eq!(find_direct_executable(&ut, None, Some("Setup.exe")).as_deref(), Some("System/UnrealTournament.exe"));
        let ford = files(&["ford.exe", "FordRace.exe", "Setup.exe"]);
        assert_eq!(find_direct_executable(&ford, Some("ford.exe"), Some("Setup.exe")).as_deref(), Some("FordRace.exe"));
    }

    /// Runs the generated script's own functions against a made-up prefix.
    #[cfg(target_os = "linux")]
    #[test]
    fn play_sh_starts_the_game_and_not_its_level_editor() {
        let dir = std::env::temp_dir().join(format!("mrr-game-pick-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let system = dir.join("drive_c/UnrealTournament/System");
        let menu = dir.join("drive_c/ProgramData/Microsoft/Windows/Start Menu/Programs/UT");
        std::fs::create_dir_all(&system).unwrap();
        std::fs::create_dir_all(&menu).unwrap();
        std::fs::write(system.join("UnrealTournament.exe"), [0; 200]).unwrap();
        std::fs::write(system.join("UnrealEd.exe"), [0; 1400]).unwrap();
        for name in ["Play Unreal Tournament on HEAT", "Play Unreal Tournament", "Unreal Tournament Editor"] {
            let exe = if name.ends_with("Editor") { "UnrealEd" } else { "UnrealTournament" };
            let link = format!("L\0\0\u{1}C:\\UNREALTOURNAMENT\\System\\{exe}.exe\0\0rest");
            std::fs::write(menu.join(format!("{name}.lnk")), link).unwrap();
        }
        let info = GameInfo { platform: GamePlatform::WindowsPc, installer: Some("Setup.exe".into()), ..Default::default() };
        let script = linux_wine_launcher("Unreal Tournament", "ut", &info, None, true);
        let start = script.find("squash() {").unwrap();
        let end = script.find("run_disc_entry() {").unwrap();
        let test = format!("set -euo pipefail\nTITLE='Unreal Tournament'\n{}\npick_game_exe /dev/null /dev/null", &script[start..end]);
        let out = std::process::Command::new("bash").arg("-c").arg(test).env("WINEPREFIX", &dir).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "UnrealTournament/System/UnrealTournament.exe", "{out:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
