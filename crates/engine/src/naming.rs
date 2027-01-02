//! Output path templating, cross-platform filename sanitisation, and collision-free naming.

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

pub const DEFAULT_CD_TEMPLATE: &str = "{artist}/{album} ({year})/{track:02} - {title}";
pub const DEFAULT_MOVIE_TEMPLATE: &str = "{name} ({year})/{name}";
pub const DEFAULT_VIDEO_TEMPLATE: &str = "{name} ({year})/{name} - {title_no:02}";

/// Conservative byte limit per path component so adding `" (99).mkv.part"` stays under 255 bytes
/// on ext4, APFS, and NTFS.
const MAX_COMPONENT_BYTES: usize = 200;

/// Key-value bindings substituted into a path template.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Vars {
    values: BTreeMap<String, String>,
}

impl Vars {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.values.insert(key.into(), value.into());
        self
    }

    pub fn num(mut self, key: impl Into<String>, value: u64) -> Self {
        self.values.insert(key.into(), value.to_string());
        self
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.values.get(key).map(String::as_str)
    }
}

impl<K: Into<String>, V: Into<String>> FromIterator<(K, V)> for Vars {
    fn from_iter<T: IntoIterator<Item = (K, V)>>(iter: T) -> Self {
        let mut values = BTreeMap::new();
        for (k, v) in iter {
            values.insert(k.into(), v.into());
        }
        Self { values }
    }
}

/// Render `template` against `vars`, sanitising every segment for Windows, macOS, and Linux, and
/// joining the result underneath `base`. Metadata values can never escape `base` or inject extra
/// directory levels.
pub fn render_path(base: &Path, template: &str, vars: &Vars, extension: Option<&str>) -> PathBuf {
    let raw_segments: Vec<&str> = template.split('/').collect();
    let mut clean_segments = Vec::with_capacity(raw_segments.len());

    for seg_tpl in raw_segments {
        let expanded = expand_segment(seg_tpl, vars);
        let cleaned = cleanup_empty_delimiters(&expanded);
        let trimmed = cleaned.trim();
        if trimmed.is_empty() {
            continue;
        }
        let sanitized = sanitize_component(trimmed);
        if !sanitized.is_empty() && sanitized != "." && sanitized != ".." {
            clean_segments.push(sanitized);
        }
    }

    if clean_segments.is_empty() {
        clean_segments.push("Untitled".to_owned());
    }

    if let Some(ext) = extension {
        let ext = ext.trim().trim_start_matches('.');
        if !ext.is_empty() {
            let ext_clean = sanitize_extension(ext);
            if !ext_clean.is_empty()
                && let Some(last) = clean_segments.last_mut()
            {
                let suffix = format!(".{ext_clean}");
                let max_stem = MAX_COMPONENT_BYTES.saturating_sub(suffix.len());
                *last = truncate_utf8_bytes(last, max_stem);
                *last = trim_trailing_space_and_dot(last).to_owned();
                if last.is_empty() {
                    *last = "Untitled".to_owned();
                }
                last.push_str(&suffix);
            }
        }
    }

    let mut out = base.to_path_buf();
    for seg in clean_segments {
        out.push(seg);
    }
    out
}

/// Whether something has this name already, also a link that leads nowhere.
fn is_taken(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

/// Return `path` if it does not exist, or the first non-existing sibling with `" (2)"`, `" (3)"`,
/// ... inserted before the extension.
pub fn unique_path(path: &Path) -> PathBuf {
    let stem = path.file_stem().map_or("Untitled".into(), |s| s.to_string_lossy());
    let ending = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    first_free(path, |n| format!("{stem} ({n}){ending}"))
}

/// The same for a folder. What comes after a dot in its name is no extension.
pub fn unique_folder(path: &Path) -> PathBuf {
    let name = path.file_name().map_or("Untitled".into(), |s| s.to_string_lossy());
    first_free(path, |n| format!("{name} ({n})"))
}

fn first_free(path: &Path, numbered: impl Fn(u32) -> String) -> PathBuf {
    if !is_taken(path) {
        return path.to_path_buf();
    }
    (2..).map(|n| path.with_file_name(numbered(n))).find(|path| !is_taken(path)).unwrap_or_else(|| path.to_path_buf())
}

/// Renames a file or folder, and fails with `AlreadyExists` rather than take the place of another. Looking first is not
/// enough: a second rip, or another Mr. Ripper, may finish one of the same name in between.
pub fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    if is_taken(to) {
        return Err(ErrorKind::AlreadyExists.into());
    }
    if from.is_dir() {
        // A folder never replaces one that has something in it, nor a file.
        return std::fs::rename(from, to).map_err(|error| match error.kind() {
            ErrorKind::DirectoryNotEmpty | ErrorKind::NotADirectory => ErrorKind::AlreadyExists.into(),
            // Windows only says that access is denied.
            _ if is_taken(to) => ErrorKind::AlreadyExists.into(),
            _ => error,
        });
    }
    match std::fs::hard_link(from, to) {
        // The second name is the finished file; that the first one stays is no failure.
        Ok(()) => {
            std::fs::remove_file(from).ok();
            return Ok(());
        }
        Err(error) if error.kind() == ErrorKind::AlreadyExists => return Err(error),
        Err(_) => {}
    }
    // Memory cards and many network shares have no links. There the name is taken first, with an empty file.
    OpenOptions::new().write(true).create_new(true).open(to)?;
    std::fs::rename(from, to).inspect_err(|_| {
        std::fs::remove_file(to).ok();
    })
}

/// Gives something finished its final name, or that name with a number when it is taken. Returns the name it got.
pub fn place(from: &Path, to: &Path) -> io::Result<PathBuf> {
    let folder = from.is_dir();
    // Each time it fails, someone else was quicker; that does not go on for long.
    for _ in 0..1000 {
        let free = if folder { unique_folder(to) } else { unique_path(to) };
        match rename_new(from, &free) {
            Ok(()) => return Ok(free),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(ErrorKind::AlreadyExists.into())
}

/// Sanitise a single filename or directory component for safe use on Windows, macOS, and Linux.
pub fn sanitize_component(input: &str) -> String {
    // 1. Strip control characters and replace characters forbidden by Windows/macOS/Linux.
    let mut buf = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c < ' ' || c == '\x7f' {
            i += 1;
            continue;
        }
        match c {
            ':' => {
                // "Movie: Subtitle" -> "Movie - Subtitle"; "12:30" -> "12-30".
                let next_space = chars.get(i + 1).is_some_and(|n| n.is_whitespace());
                let prev_space = buf.ends_with(char::is_whitespace);
                if next_space && !prev_space {
                    buf.push_str(" -");
                } else {
                    buf.push('-');
                }
            }
            '/' | '\\' | '<' | '>' | '"' | '|' | '?' | '*' => {
                buf.push(' ');
            }
            _ => buf.push(c),
        }
        i += 1;
    }

    // 2. Collapse whitespace and strip leading dots (avoids hidden files, "." and "..") plus
    //    trailing spaces and dots (forbidden on Windows).
    let collapsed = collapse_whitespace(&buf);
    let stripped = collapsed.trim_start_matches(['.', ' ']);
    let trimmed = trim_trailing_space_and_dot(stripped);

    if trimmed.is_empty() {
        return "Untitled".to_owned();
    }

    // 3. Guard Windows reserved device names (CON, PRN, AUX, NUL, COM1-9, LPT1-9), including
    //    when followed by an extension ("CON.mkv").
    let guarded = guard_windows_reserved(trimmed);

    // 4. Enforce component byte length limit and re-trim any trailing dots/spaces exposed.
    let truncated = truncate_utf8_bytes(&guarded, MAX_COMPONENT_BYTES);
    let final_str = trim_trailing_space_and_dot(&truncated);
    let final_str = guard_windows_reserved(final_str);
    if final_str.is_empty() {
        "Untitled".to_owned()
    } else {
        final_str
    }
}

fn sanitize_extension(ext: &str) -> String {
    ext.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect()
}

fn expand_segment(segment_template: &str, vars: &Vars) -> String {
    let mut out = String::with_capacity(segment_template.len());
    let chars: Vec<char> = segment_template.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        match chars[i] {
            '{' => {
                if chars.get(i + 1) == Some(&'{') {
                    out.push('{');
                    i += 2;
                    continue;
                }
                if let Some(rel_end) = chars[i + 1..].iter().position(|&c| c == '}') {
                    let spec: String = chars[i + 1..i + 1 + rel_end].iter().collect();
                    let formatted = format_placeholder(&spec, vars);
                    // Neutralise path separators in metadata values so they never split segments.
                    for ch in formatted.chars() {
                        match ch {
                            '/' | '\\' | '\0' => out.push(' '),
                            other => out.push(other),
                        }
                    }
                    i += rel_end + 2;
                } else {
                    out.push('{');
                    i += 1;
                }
            }
            '}' => {
                if chars.get(i + 1) == Some(&'}') {
                    out.push('}');
                    i += 2;
                } else {
                    out.push('}');
                    i += 1;
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

fn format_placeholder(spec: &str, vars: &Vars) -> String {
    let (key, fmt) = match spec.split_once(':') {
        Some((k, f)) => (k.trim(), Some(f.trim())),
        None => (spec.trim(), None),
    };
    let raw = vars.get(key).unwrap_or("").trim();
    if raw.is_empty() {
        return String::new();
    }
    if let Some(fmt) = fmt {
        // Support zero-padded widths like "02", "03", or plain numeric widths like "2".
        let zero_pad = fmt.starts_with('0');
        if let Ok(width) = fmt.parse::<usize>()
            && let Ok(num) = raw.parse::<u64>()
        {
            return if zero_pad {
                format!("{num:0width$}")
            } else {
                format!("{num:width$}")
            };
        }
    }
    raw.to_owned()
}

/// Remove empty `()` / `[]` left behind when an optional variable (such as `{year}`) is empty,
/// and strip dangling leading/trailing `" - "` separators.
fn cleanup_empty_delimiters(s: &str) -> String {
    let mut cur = s.to_owned();
    loop {
        let next = cur
            .replace("()", "")
            .replace("( )", "")
            .replace("[]", "")
            .replace("[ ]", "");
        if next == cur {
            break;
        }
        cur = next;
    }
    let collapsed = collapse_whitespace(&cur);
    let trimmed = collapsed.trim();
    let trimmed = trimmed.strip_prefix("- ").unwrap_or(trimmed);
    let trimmed = trimmed.strip_suffix(" -").unwrap_or(trimmed);
    trimmed.trim().to_owned()
}

fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = false;
    for c in s.chars() {
        if c.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(c);
            prev_ws = false;
        }
    }
    out.trim().to_owned()
}

fn trim_trailing_space_and_dot(s: &str) -> &str {
    s.trim_end_matches([' ', '.'])
}

fn is_windows_reserved_stem(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn guard_windows_reserved(name: &str) -> String {
    let (stem, rest) = match name.split_once('.') {
        Some((s, r)) => (s, Some(r)),
        None => (name, None),
    };
    if is_windows_reserved_stem(stem.trim_end()) {
        match rest {
            Some(r) => format!("{stem}_.{r}"),
            None => format!("{stem}_"),
        }
    } else {
        name.to_owned()
    }
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_cd_and_video_templates() {
        let vars = Vars::new()
            .set("artist", "Pink Floyd")
            .set("album", "The Dark Side of the Moon")
            .set("year", "1973")
            .num("track", 4)
            .set("title", "Time");
        let path = render_path(Path::new("/music"), DEFAULT_CD_TEMPLATE, &vars, Some("flac"));
        assert_eq!(
            path,
            PathBuf::from("/music/Pink Floyd/The Dark Side of the Moon (1973)/04 - Time.flac")
        );

        let vvars = Vars::new()
            .set("name", "Avatar Aang the Last Airbender")
            .set("year", "2005")
            .num("title_no", 2);
        let vpath = render_path(Path::new("/videos"), DEFAULT_VIDEO_TEMPLATE, &vvars, Some("mkv"));
        assert_eq!(
            vpath,
            PathBuf::from(
                "/videos/Avatar Aang the Last Airbender (2005)/Avatar Aang the Last Airbender - 02.mkv"
            )
        );
    }

    #[test]
    fn cleans_missing_optional_year() {
        let vars = Vars::new()
            .set("artist", "Miles Davis")
            .set("album", "Kind of Blue")
            .num("track", 1)
            .set("title", "So What");
        let path = render_path(Path::new("/music"), DEFAULT_CD_TEMPLATE, &vars, Some("flac"));
        assert_eq!(path, PathBuf::from("/music/Miles Davis/Kind of Blue/01 - So What.flac"));
    }

    #[test]
    fn prevents_path_escape_from_metadata() {
        let vars = Vars::new()
            .set("artist", "../../etc")
            .set("album", "AC/DC\\Live")
            .num("track", 1)
            .set("title", "..\\..\\passwd");
        let base = Path::new("/safe/output");
        let path = render_path(base, DEFAULT_CD_TEMPLATE, &vars, Some("flac"));
        assert!(path.starts_with(base));
        for comp in path.strip_prefix(base).unwrap().components() {
            let s = comp.as_os_str().to_string_lossy();
            assert_ne!(s, "..");
            assert_ne!(s, ".");
        }
    }

    #[test]
    fn sanitises_reserved_names_dots_and_length() {
        assert_eq!(sanitize_component("CON"), "CON_");
        assert_eq!(sanitize_component("aux.txt"), "aux_.txt");
        assert_eq!(sanitize_component("lpt9"), "lpt9_");
        assert_eq!(sanitize_component("trailing...   "), "trailing");
        assert_eq!(sanitize_component("..."), "Untitled");
        assert_eq!(sanitize_component("Star Wars: A New Hope?"), "Star Wars - A New Hope");

        let huge = "é".repeat(150); // 300 UTF-8 bytes
        let safe = sanitize_component(&huge);
        assert!(safe.len() <= MAX_COMPONENT_BYTES);
        assert!(std::str::from_utf8(safe.as_bytes()).is_ok());
    }

    #[test]
    fn unique_path_never_overwrites() {
        let dir = std::env::temp_dir().join(format!("mrr-naming-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let p1 = dir.join("Movie.mkv");
        assert_eq!(unique_path(&p1), p1);

        std::fs::write(&p1, b"x").unwrap();
        let p2 = unique_path(&p1);
        assert_eq!(p2, dir.join("Movie (2).mkv"));

        std::fs::write(&p2, b"x").unwrap();
        let p3 = unique_path(&p1);
        assert_eq!(p3, dir.join("Movie (3).mkv"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nothing_is_replaced_when_many_finish_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let (file, folder) = (dir.path().join("Film (2018).mkv"), dir.path().join("Dr. Game 2.0"));
        std::thread::scope(|scope| {
            for n in 0..40 {
                let (dir, file, folder) = (dir.path(), &file, &folder);
                scope.spawn(move || {
                    let (a, b) = (dir.join(format!("part-{n}")), dir.join(format!("parts-{n}")));
                    std::fs::write(&a, n.to_string()).unwrap();
                    std::fs::create_dir(&b).unwrap();
                    std::fs::write(b.join("x"), n.to_string()).unwrap();
                    assert_eq!(std::fs::read_to_string(place(&a, file).unwrap()).unwrap(), n.to_string());
                    assert_eq!(std::fs::read_to_string(place(&b, folder).unwrap().join("x")).unwrap(), n.to_string());
                });
            }
        });
        let mut names: Vec<_> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        assert_eq!(names.len(), 80, "{names:?}");
        assert!(names.contains(&"Dr. Game 2.0 (40)".to_owned()) && names.contains(&"Film (2018) (40).mkv".to_owned()), "{names:?}");
    }

    #[test]
    fn rename_new_refuses_what_is_there() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        std::fs::write(at("new"), "new").unwrap();
        std::fs::write(at("old"), "old").unwrap();
        std::fs::create_dir(at("folder")).unwrap();
        for to in ["old", "folder"] {
            assert_eq!(rename_new(&at("new"), &at(to)).unwrap_err().kind(), ErrorKind::AlreadyExists);
            assert_eq!(rename_new(&at("folder"), &at("old")).unwrap_err().kind(), ErrorKind::AlreadyExists);
        }
        assert_eq!(std::fs::read(at("old")).unwrap(), b"old");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("nowhere", at("link")).unwrap();
            assert_eq!(unique_path(&at("link")), at("link (2)"), "a link to a share that is away");
        }
    }
}
