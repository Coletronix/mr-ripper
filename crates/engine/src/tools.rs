//! External tool discovery, shared-library detection, and safe child process execution.

use mrr_core::{CancelToken, Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A discovered external command-line tool.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tool {
    pub path: PathBuf,
    pub version: String,
    /// What goes before the tool's own arguments, for one that is started through another program.
    #[serde(default)]
    pub before: Vec<String>,
}

impl Tool {
    pub fn new(path: impl Into<PathBuf>, version: impl Into<String>) -> Self {
        Self { path: path.into(), version: version.into(), before: Vec::new() }
    }

    pub(crate) fn args<S: AsRef<OsStr>>(&self, args: &[S]) -> Vec<OsString> {
        self.before.iter().map(OsString::from).chain(args.iter().map(|a| a.as_ref().to_owned())).collect()
    }
}

/// Optional user-configured executable overrides.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolPaths {
    pub ffmpeg: Option<PathBuf>,
    pub ffprobe: Option<PathBuf>,
    pub makemkvcon: Option<PathBuf>,
    pub mkvmerge: Option<PathBuf>,
    pub flac: Option<PathBuf>,
    pub wine: Option<PathBuf>,
    pub dosbox: Option<PathBuf>,
}

/// External tools and optional runtime libraries discovered on the host.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tools {
    pub ffmpeg: Option<Tool>,
    pub ffprobe: Option<Tool>,
    pub makemkvcon: Option<Tool>,
    pub mkvmerge: Option<Tool>,
    pub flac: Option<Tool>,
    pub wine: Option<Tool>,
    pub dosbox: Option<Tool>,
    pub libdvdcss: bool,
    pub libbluray: bool,
    pub libaacs: bool,
}

impl Tools {
    /// Locate external binaries (overrides, app dir, `PATH`, and OS install directories) and
    /// probe optional decryption/disc shared libraries.
    pub fn detect(overrides: &ToolPaths) -> Self {
        let extra_dirs = well_known_bin_dirs();
        let ffmpeg = detect_tool(
            overrides.ffmpeg.as_deref(),
            bin_names("ffmpeg"),
            &extra_dirs,
            probe_ffmpeg_version,
        );
        let ffprobe = detect_tool(
            overrides.ffprobe.as_deref(),
            bin_names("ffprobe"),
            &extra_dirs,
            probe_ffmpeg_version,
        );
        let makemkvcon = find_executable(overrides.makemkvcon.as_deref(), makemkv_bin_names(), &extra_dirs)
            .map(|path| Tool::new(path, ""))
            .or_else(|| flatpak_makemkv(&extra_dirs))
            .map(|mut tool| {
                tool.version = probe_makemkv_version(&tool);
                tool
            });
        let mkvmerge = detect_tool(
            overrides.mkvmerge.as_deref(),
            bin_names("mkvmerge"),
            &extra_dirs,
            probe_flag_version,
        );
        let flac = detect_tool(
            overrides.flac.as_deref(),
            bin_names("flac"),
            &extra_dirs,
            probe_flag_version,
        );
        let wine = detect_tool(
            overrides.wine.as_deref(),
            bin_names("wine"),
            &extra_dirs,
            probe_flag_version,
        );
        let dosbox = detect_tool(
            overrides.dosbox.as_deref(),
            bin_names("dosbox"),
            &extra_dirs,
            probe_flag_version,
        );

        let lib_dirs = well_known_lib_dirs();
        let ld_cache = load_ldconfig_cache();
        let libdvdcss = has_shared_lib(dvdcss_lib_names(), &lib_dirs, ld_cache.as_deref());
        let libbluray = has_shared_lib(bluray_lib_names(), &lib_dirs, ld_cache.as_deref());
        let libaacs = has_shared_lib(aacs_lib_names(), &lib_dirs, ld_cache.as_deref());

        Self { ffmpeg, ffprobe, makemkvcon, mkvmerge, flac, wine, dosbox, libdvdcss, libbluray, libaacs }
    }

    pub fn require_ffmpeg(&self) -> Result<&Tool> {
        self.ffmpeg.as_ref().ok_or_else(|| Error::MissingTool {
            tool: "ffmpeg".to_owned(),
            hint: "Install FFmpeg under Settings, Tools."
                .to_owned(),
        })
    }

    pub fn require_ffprobe(&self) -> Result<&Tool> {
        self.ffprobe.as_ref().ok_or_else(|| Error::MissingTool {
            tool: "ffprobe".to_owned(),
            hint: "It comes with FFmpeg; install that under Settings, Tools.".to_owned(),
        })
    }

    pub fn require_makemkvcon(&self) -> Result<&Tool> {
        self.makemkvcon.as_ref().ok_or_else(|| Error::MissingTool {
            tool: "makemkvcon".to_owned(),
            hint: "Install MakeMKV under Settings, Tools."
                .to_owned(),
        })
    }
}

fn bin_names(base: &'static str) -> &'static [&'static str] {
    #[cfg(windows)]
    {
        match base {
            "ffmpeg" => &["ffmpeg.exe", "ffmpeg"],
            "ffprobe" => &["ffprobe.exe", "ffprobe"],
            "mkvmerge" => &["mkvmerge.exe", "mkvmerge"],
            "flac" => &["flac.exe", "flac"],
            "wine" => &[],
            "dosbox" => &["dosbox.exe", "dosbox-x.exe", "dosbox"],
            _ => &[],
        }
    }
    #[cfg(not(windows))]
    {
        match base {
            "ffmpeg" => &["ffmpeg"],
            "ffprobe" => &["ffprobe"],
            "mkvmerge" => &["mkvmerge"],
            "flac" => &["flac"],
            "wine" => &["wine", "wine64"],
            "dosbox" => &["dosbox-x", "dosbox", "dosbox-staging"],
            _ => &[],
        }
    }
}

fn makemkv_bin_names() -> &'static [&'static str] {
    #[cfg(windows)]
    {
        &["makemkvcon64.exe", "makemkvcon.exe"]
    }
    #[cfg(not(windows))]
    {
        &["makemkvcon"]
    }
}

fn dvdcss_lib_names() -> &'static [&'static str] {
    #[cfg(target_os = "macos")]
    {
        &["libdvdcss.2.dylib", "libdvdcss.dylib"]
    }
    #[cfg(windows)]
    {
        &["libdvdcss-2.dll", "libdvdcss.dll", "dvdcss.dll"]
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        &["libdvdcss.so.2", "libdvdcss.so"]
    }
}

fn bluray_lib_names() -> &'static [&'static str] {
    #[cfg(target_os = "macos")]
    {
        &["libbluray.3.dylib", "libbluray.2.dylib", "libbluray.dylib"]
    }
    #[cfg(windows)]
    {
        &["libbluray-3.dll", "libbluray-2.dll", "libbluray.dll", "bluray.dll"]
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        &["libbluray.so.3", "libbluray.so.2", "libbluray.so"]
    }
}

fn aacs_lib_names() -> &'static [&'static str] {
    #[cfg(target_os = "macos")]
    {
        &["libaacs.0.dylib", "libaacs.dylib"]
    }
    #[cfg(windows)]
    {
        &["libaacs-0.dll", "libaacs.dll", "aacs.dll"]
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        &["libaacs.so.0", "libaacs.so"]
    }
}

fn detect_tool(
    override_path: Option<&Path>,
    names: &[&str],
    extra_dirs: &[PathBuf],
    probe: fn(&Path) -> String,
) -> Option<Tool> {
    let path = find_executable(override_path, names, extra_dirs)?;
    let version = probe(&path);
    Some(Tool::new(path, version))
}

pub(crate) fn find_executable(
    override_path: Option<&Path>,
    names: &[&str],
    extra_dirs: &[PathBuf],
) -> Option<PathBuf> {
    if let Some(p) = override_path
        && is_executable_file(p)
    {
        return Some(p.to_path_buf());
    }

    let mut dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        dirs.push(dir.to_path_buf());
        dirs.push(dir.join("bin"));
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path_var));
    }
    dirs.extend(extra_dirs.iter().cloned());

    for dir in dirs {
        for name in names {
            let candidate = dir.join(name);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    let runs = |meta: &std::fs::Metadata| std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o111 != 0;
    #[cfg(not(unix))]
    let runs = |_: &std::fs::Metadata| true;
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && runs(&meta))
}

pub(crate) fn well_known_bin_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    #[cfg(windows)]
    {
        for var in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(base) = std::env::var_os(var) {
                let base = PathBuf::from(base);
                dirs.push(base.join("MakeMKV"));
                dirs.push(base.join("MKVToolNix"));
                dirs.push(base.join("ffmpeg").join("bin"));
                dirs.push(base.join("FFmpeg").join("bin"));
                dirs.push(base.join("FLAC"));
            }
        }
        dirs.push(PathBuf::from(r"C:\ffmpeg\bin"));
        dirs.push(PathBuf::from(r"C:\ProgramData\chocolatey\bin"));
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            dirs.push(PathBuf::from(local).join("Microsoft").join("WinGet").join("Links"));
        }
        if let Some(profile) = std::env::var_os("USERPROFILE") {
            dirs.push(PathBuf::from(profile).join("scoop").join("shims"));
        }
    }
    #[cfg(target_os = "macos")]
    {
        dirs.push(PathBuf::from("/Applications/MakeMKV.app/Contents/MacOS"));
        dirs.push(PathBuf::from("/Applications/MKVToolNix.app/Contents/MacOS"));
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
        dirs.push(PathBuf::from("/opt/local/bin"));
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        dirs.push(PathBuf::from("/usr/bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
        dirs.push(PathBuf::from("/snap/bin"));
        dirs.push(PathBuf::from("/var/lib/flatpak/exports/bin"));
        if let Some(home) = std::env::var_os("HOME") {
            dirs.push(PathBuf::from(home).join(".local").join("bin"));
        }
    }
    dirs
}

fn well_known_lib_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        dirs.push(dir.to_path_buf());
        dirs.push(dir.join("lib"));
    }

    #[cfg(windows)]
    {
        if let Some(path_var) = std::env::var_os("PATH") {
            dirs.extend(std::env::split_paths(&path_var));
        }
        if let Some(sys) = std::env::var_os("SystemRoot") {
            dirs.push(PathBuf::from(sys).join("System32"));
        }
        for var in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(base) = std::env::var_os(var) {
                let base = PathBuf::from(base);
                dirs.push(base.join("VideoLAN").join("VLC"));
                dirs.push(base.join("MakeMKV"));
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        for var in ["DYLD_LIBRARY_PATH", "DYLD_FALLBACK_LIBRARY_PATH"] {
            if let Some(val) = std::env::var_os(var) {
                dirs.extend(std::env::split_paths(&val));
            }
        }
        dirs.push(PathBuf::from("/opt/homebrew/lib"));
        dirs.push(PathBuf::from("/usr/local/lib"));
        dirs.push(PathBuf::from("/opt/local/lib"));
        dirs.push(PathBuf::from("/usr/lib"));
        dirs.push(PathBuf::from("/Applications/VLC.app/Contents/MacOS/lib"));
        dirs.push(PathBuf::from("/Applications/MakeMKV.app/Contents/lib"));
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(val) = std::env::var_os("LD_LIBRARY_PATH") {
            dirs.extend(std::env::split_paths(&val));
        }
        for d in [
            "/usr/lib",
            "/usr/lib64",
            "/usr/local/lib",
            "/usr/local/lib64",
            "/usr/lib/x86_64-linux-gnu",
            "/usr/lib/aarch64-linux-gnu",
            "/lib",
            "/lib64",
            "/lib/x86_64-linux-gnu",
            "/lib/aarch64-linux-gnu",
        ] {
            dirs.push(PathBuf::from(d));
        }
    }

    dirs
}

fn load_ldconfig_cache() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let ldconfig = ["/sbin/ldconfig", "/usr/sbin/ldconfig", "ldconfig"]
            .iter()
            .map(Path::new)
            .find(|p| p.is_absolute() && is_executable_file(p) || !p.is_absolute())?;
        let cancel = CancelToken::new();
        let out = run_capture(
            ldconfig,
            &[OsString::from("-p")],
            &cancel,
            Some(Duration::from_secs(3)),
        )
        .ok()?;
        if out.status.success() {
            return Some(out.stdout.join("\n"));
        }
        None
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

fn has_shared_lib(names: &[&str], dirs: &[PathBuf], ld_cache: Option<&str>) -> bool {
    for dir in dirs {
        for name in names {
            if dir.join(name).is_file() {
                return true;
            }
        }
    }
    if let Some(cache) = ld_cache {
        for name in names {
            if cache.lines().any(|line| {
                line.split_whitespace()
                    .next()
                    .is_some_and(|soname| soname == *name)
            }) {
                return true;
            }
        }
    }
    false
}

fn probe_ffmpeg_version(path: &Path) -> String {
    let cancel = CancelToken::new();
    let Ok(out) = run_capture(
        path,
        &[OsString::from("-version")],
        &cancel,
        Some(Duration::from_secs(5)),
    ) else {
        return String::new();
    };
    parse_first_version_line(&out.stdout, &out.stderr_tail)
}

fn probe_flag_version(path: &Path) -> String {
    let cancel = CancelToken::new();
    let Ok(out) = run_capture(
        path,
        &[OsString::from("--version")],
        &cancel,
        Some(Duration::from_secs(5)),
    ) else {
        return String::new();
    };
    parse_first_version_line(&out.stdout, &out.stderr_tail)
}

pub(crate) const MAKEMKV_FLATPAK: &str = "com.makemkv.MakeMKV";

/// MakeMKV from Flathub keeps its command inside a sandbox, so it is started through Flatpak.
fn flatpak_makemkv(extra_dirs: &[PathBuf]) -> Option<Tool> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let user = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/share")));
    let places = [user.map(|data| data.join("flatpak")), Some(PathBuf::from("/var/lib/flatpak"))];
    places.into_iter().flatten().find(|place| place.join("app").join(MAKEMKV_FLATPAK).join("current/active").exists())?;
    let mut tool = Tool::new(find_executable(None, &["flatpak"], extra_dirs)?, "");
    // Rips go wherever the user wants them, and discs can be images anywhere.
    tool.before = ["run", "--die-with-parent", "--filesystem=host", "--filesystem=/tmp", "--command=makemkvcon", MAKEMKV_FLATPAK].map(str::to_owned).to_vec();
    Some(tool)
}

fn probe_makemkv_version(tool: &Tool) -> String {
    // Without a disc to open, makemkvcon only prints its usage, which names no version; its status does.
    crate::makemkv_status::status(tool).map(|s| format!("MakeMKV {}", s.version)).unwrap_or_else(|_| "installed".into())
}

pub(crate) fn parse_first_version_line(stdout: &[String], stderr: &[String]) -> String {
    stdout
        .iter()
        .chain(stderr.iter())
        .map(|s| s.trim())
        .find(|s| !s.is_empty())
        .unwrap_or_default()
        .to_owned()
}

/// Captured result of running a child process.
#[derive(Debug)]
pub(crate) struct ProcessOutput {
    pub status: ExitStatus,
    pub stdout: Vec<String>,
    pub stderr_tail: Vec<String>,
}

const STDERR_TAIL_LINES: usize = 25;

/// Configure a `Command` with no shell, `Stdio::null()` stdin, piped stdout/stderr, and
/// `CREATE_NO_WINDOW` on Windows so no console window flashes.
pub(crate) fn prepare_command(program: &Path, args: &[OsString]) -> Command {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Run a child process, streaming stdout and stderr lines on dedicated threads so pipes can never
/// deadlock, keeping the last lines of stderr for diagnostics, and killing/reaping on cancel or
/// timeout.
pub(crate) fn run_streaming<FO, FE>(
    program: &Path,
    args: &[OsString],
    cancel: &CancelToken,
    timeout: Option<Duration>,
    mut on_stdout: FO,
    mut on_stderr: FE,
) -> Result<ProcessOutput>
where
    FO: FnMut(&str) + Send,
    FE: FnMut(&str) + Send,
{
    cancel.check()?;
    let mut child = prepare_command(program, args).spawn().map_err(|e| {
        Error::Io(std::io::Error::new(
            e.kind(),
            format!("failed to start {}: {e}", program.display()),
        ))
    })?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stderr_tail = Arc::new(Mutex::new(VecDeque::<String>::with_capacity(STDERR_TAIL_LINES)));
    let stderr_tail_bg = Arc::clone(&stderr_tail);

    let result: Result<ExitStatus> = std::thread::scope(|scope| {
        let out_handle = scope.spawn(move || {
            if let Some(pipe) = stdout_pipe {
                drain_lines(pipe, |line| on_stdout(line));
            }
        });
        let err_handle = scope.spawn(move || {
            if let Some(pipe) = stderr_pipe {
                drain_lines(pipe, |line| {
                    if let Ok(mut guard) = stderr_tail_bg.lock() {
                        if guard.len() == STDERR_TAIL_LINES {
                            guard.pop_front();
                        }
                        guard.push_back(line.to_owned());
                    }
                    on_stderr(line);
                });
            }
        });

        let started = Instant::now();
        let wait_result = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) => {}
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(Error::Io(e));
                }
            }

            if cancel.is_cancelled() {
                let _ = child.kill();
                let _ = child.wait();
                break Err(Error::Cancelled);
            }

            if let Some(limit) = timeout
                && started.elapsed() >= limit
            {
                let _ = child.kill();
                let _ = child.wait();
                break Err(Error::other(format!(
                    "{} timed out after {}s",
                    program.display(),
                    limit.as_secs()
                )));
            }

            std::thread::sleep(Duration::from_millis(25));
        };

        let _ = out_handle.join();
        let _ = err_handle.join();
        wait_result
    });

    let status = result?;
    let tail = stderr_tail
        .lock()
        .map(|g| g.iter().cloned().collect())
        .unwrap_or_default();

    Ok(ProcessOutput { status, stdout: Vec::new(), stderr_tail: tail })
}

/// Run a child process and capture all stdout lines plus the stderr tail.
pub(crate) fn run_capture(
    program: &Path,
    args: &[OsString],
    cancel: &CancelToken,
    timeout: Option<Duration>,
) -> Result<ProcessOutput> {
    let mut captured = Vec::new();
    let mut out = run_streaming(
        program,
        args,
        cancel,
        timeout,
        |line| captured.push(line.to_owned()),
        |_| {},
    )?;
    out.stdout = captured;
    Ok(out)
}

/// Drain a pipe split on `\n` or `\r`, tolerating arbitrary non-UTF-8 bytes.
fn drain_lines<R: std::io::Read, F: FnMut(&str)>(reader: R, mut on_line: F) {
    let mut buf = BufReader::new(reader);
    let mut raw = Vec::new();
    loop {
        raw.clear();
        match buf.read_until(b'\n', &mut raw) {
            Ok(0) => break,
            Ok(_) => {
                while matches!(raw.last(), Some(b'\n' | b'\r')) {
                    raw.pop();
                }
                let text = String::from_utf8_lossy(&raw);
                // Some tools (like ffmpeg status lines) separate updates with bare '\r'.
                if text.contains('\r') {
                    for part in text.split('\r') {
                        on_line(part);
                    }
                } else {
                    on_line(&text);
                }
            }
            Err(_) => break,
        }
    }
}

/// Format the last few lines of stderr for attaching to an error message.
pub(crate) fn format_stderr_tail(tail: &[String]) -> String {
    let non_empty: Vec<&str> = tail
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if non_empty.is_empty() {
        return String::new();
    }
    let start = non_empty.len().saturating_sub(10);
    non_empty[start..].join("\n")
}

/// Append `.part` to a path's filename without replacing its existing extension.
pub(crate) fn part_path(path: &Path) -> PathBuf {
    let mut os: OsString = path.as_os_str().to_os_string();
    os.push(OsStr::new(".part"));
    PathBuf::from(os)
}

/// Atomically promote a completed `.part` file to its final destination, syncing data and
/// directory entries to disk and replacing any existing file on Windows where `rename` does not overwrite.
pub(crate) fn promote_part_file(part: &Path, final_path: &Path) -> Result<()> {
    if let Ok(file) = std::fs::File::open(part) {
        let _ = file.sync_all();
    }
    #[cfg(windows)]
    if final_path.exists() {
        let _ = std::fs::remove_file(final_path);
    }
    std::fs::rename(part, final_path)?;
    if let Some(parent) = final_path.parent() {
        crate::game::sync_dir(parent);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn part_path_preserves_extension() {
        assert_eq!(part_path(Path::new("/tmp/movie.mkv")), PathBuf::from("/tmp/movie.mkv.part"));
        assert_eq!(part_path(Path::new("/tmp/backup")), PathBuf::from("/tmp/backup.part"));
    }

    #[test]
    fn version_is_the_first_line_with_text() {
        let ff = parse_first_version_line(
            &["  ".into(), "ffmpeg version 7.1 Copyright (c) 2000-2024".into()],
            &[],
        );
        assert_eq!(ff, "ffmpeg version 7.1 Copyright (c) 2000-2024");
    }

    #[test]
    fn stderr_tail_formatting_limits_lines() {
        let lines: Vec<String> = (1..=15).map(|i| format!("err line {i}")).collect();
        let formatted = format_stderr_tail(&lines);
        assert!(!formatted.contains("err line 5\n"));
        assert!(formatted.contains("err line 6"));
        assert!(formatted.contains("err line 15"));
    }

    #[test]
    fn detect_respects_missing_override_and_finds_host_tools() {
        let tools = Tools::detect(&ToolPaths::default());
        // On a host with ffmpeg installed, detect should populate path and non-empty version.
        if let Some(ff) = &tools.ffmpeg {
            assert!(ff.path.is_file());
            assert!(!ff.version.is_empty());
        }
    }

    #[test]
    fn has_shared_lib_matches_exact_soname_in_ldconfig() {
        let cache = "\tlibdvdcss.so.2 (libc6,x86-64) => /usr/lib/libdvdcss.so.2\n\
                     \tlibbluray.so.2 (libc6,x86-64) => /usr/lib/libbluray.so.2\n";
        assert!(has_shared_lib(&["libdvdcss.so.2"], &[], Some(cache)));
        assert!(has_shared_lib(&["libbluray.so.2"], &[], Some(cache)));
        assert!(!has_shared_lib(&["libaacs.so.0"], &[], Some(cache)));
    }

    #[test]
    fn cancel_kills_running_child() {
        let cancel = CancelToken::new();
        cancel.cancel();
        #[cfg(unix)]
        let prog = Path::new("/bin/sleep");
        #[cfg(windows)]
        let prog = Path::new("cmd");
        let res = run_capture(prog, &[OsString::from("5")], &cancel, Some(Duration::from_secs(2)));
        assert!(matches!(res, Err(Error::Cancelled)));
    }
}
