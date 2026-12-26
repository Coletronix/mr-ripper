//! Helps to install what a disc needs: which part, where it officially comes from on this system, and doing it.
//!
//! Nothing here runs by itself. The user is shown the commands and starts them.
use crate::tools::{MAKEMKV_FLATPAK, Tool, Tools, find_executable, run_streaming, well_known_bin_dirs};
use mrr_core::{CancelToken, Error, Need, Result};
use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};

pub const BUY_KEY: &str = "https://www.makemkv.com/buy/";
/// The makers give away a key while MakeMKV is in beta, and replace it every month or two.
pub const BETA_KEY: &str = "https://forum.makemkv.com/forum/viewtopic.php?t=1053";
pub const DRIVES_4K: &str = "https://forum.makemkv.com/forum/viewtopic.php?t=19634";
pub const ABOUT_LIBREDRIVE: &str = "https://forum.makemkv.com/forum/viewtopic.php?t=18856";
const MAKEMKV_PAGE: &str = "https://www.makemkv.com/download/";
const MAKEMKV_LINUX_PAGE: &str = "https://forum.makemkv.com/forum/viewtopic.php?t=224";
const FLATHUB: &str = "https://dl.flathub.org/repo/flathub.flatpakrepo";

/// Something that can be installed or set up on this computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Part {
    Ffmpeg,
    DvdCss,
    MakeMkv,
    Java,
    /// Linux: the `sg` module.
    DriveDriver,
    /// Linux: the group that may use the drive.
    DriveAccess,
}

impl Part {
    pub fn name(self) -> &'static str {
        match self {
            Self::Ffmpeg => "FFmpeg",
            Self::DvdCss => "libdvdcss",
            Self::MakeMkv => "MakeMKV",
            Self::Java => "Java",
            Self::DriveDriver => "the drive's driver",
            Self::DriveAccess => "access to the drive",
        }
    }
}

/// A headline and a sentence or two for something a disc needs.
pub fn words(need: Need) -> (&'static str, &'static str) {
    match need {
        Need::DvdReader => ("This DVD is copy-protected", "Mr. Ripper reads protected DVDs with one more piece of software, which it may not include. It can install it for you."),
        Need::MakeMkv => (
            "This disc is copy-protected",
            "MakeMKV unlocks it. That is a separate program by GuinpinSoft. DVDs are free with it; Blu-ray and 4K discs are free for 30 days and then need a key.",
        ),
        Need::TrialNotStarted => ("MakeMKV's free trial has not started", "Open MakeMKV once, open this disc in it and agree to the 30-day trial. Then read the disc again here. If you have a key, enter it below instead."),
        Need::TrialOver => ("MakeMKV's free trial is over", "Blu-ray and 4K discs need a key from now on. DVDs go on without one."),
        Need::KeyExpired => ("Your MakeMKV key has run out", "Enter a new one to go on with Blu-ray and 4K discs. DVDs work without one."),
        Need::MakeMkvTooOld => ("MakeMKV has to be updated", "Without a key, each version stops about two months after it came out. Updating is free."),
        Need::Drive4k => ("This drive cannot read 4K discs", "It plays Blu-rays, but its firmware holds back the data of 4K discs, and no program can get around that. Some drives can be changed with other firmware, others cannot."),
        Need::Java => ("MakeMKV would like Java for this disc", "This disc's menu is a Java program. With Java, MakeMKV can tell the real film from the decoys more reliably."),
        Need::DriveDriver => ("Linux has not loaded its driver for disc drives", "MakeMKV needs the module called sg to talk to the drive directly."),
        Need::DriveAccess => ("You may not use this drive yet", "Your user has to be in the group the drive belongs to. Sign out and in again afterwards."),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Linux,
    Mac,
    Windows,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Packages {
    Apt,
    Pacman,
    Dnf,
    Zypper,
    Unknown,
}

/// What this computer installs software with.
#[derive(Clone, Debug)]
pub struct System {
    pub os: Os,
    pub packages: Packages,
    pub flatpak: bool,
    pub brew: Option<PathBuf>,
    pub winget: bool,
}

impl System {
    pub fn here() -> Self {
        let dirs = well_known_bin_dirs();
        let find = |name: &str| find_executable(None, &[name], &dirs);
        let os = if cfg!(windows) { Os::Windows } else if cfg!(target_os = "macos") { Os::Mac } else { Os::Linux };
        let packages = match os {
            Os::Linux => [("apt-get", Packages::Apt), ("pacman", Packages::Pacman), ("dnf", Packages::Dnf), ("zypper", Packages::Zypper)]
                .into_iter()
                .find(|(name, _)| find(name).is_some())
                .map_or(Packages::Unknown, |p| p.1),
            _ => Packages::Unknown,
        };
        // Windows keeps winget among its app aliases, which are not ordinary files.
        let winget = os == Os::Windows
            && std::env::var_os("LOCALAPPDATA").is_some_and(|local| std::fs::symlink_metadata(Path::new(&local).join(r"Microsoft\WindowsApps\winget.exe")).is_ok());
        Self { os, packages, flatpak: os == Os::Linux && find("flatpak").is_some(), brew: find("brew").filter(|_| os == Os::Mac), winget }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Command {
    /// "Downloading MakeMKV".
    pub title: &'static str,
    pub program: String,
    pub args: Vec<String>,
    /// Asks for the administrator's password first.
    pub admin: bool,
}

/// As it would be typed.
impl fmt::Display for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.admin {
            f.write_str("sudo ")?;
        }
        f.write_str(&self.program)?;
        for arg in &self.args {
            if arg.contains([' ', '&', '>', '\\']) { write!(f, " '{arg}'")? } else { write!(f, " {arg}")? }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Way {
    /// Mr. Ripper can do it when asked to.
    Install { part: Part, from: &'static str, commands: Vec<Command>, sign_in_again: bool },
    /// It has to be done by hand on this system.
    Page { part: Part, url: &'static str, steps: &'static str },
}

fn command(title: &'static str, program: &str, args: &[&str]) -> Command {
    Command { title, program: program.to_owned(), args: args.iter().map(|a| (*a).to_owned()).collect(), admin: false }
}

fn admin(title: &'static str, program: &str, args: &[&str]) -> Command {
    Command { admin: true, ..command(title, program, args) }
}

/// Installs one of the distribution's packages.
fn package(system: &System, title: &'static str, apt: &str, pacman: &str, dnf: &str, zypper: &str) -> Option<Command> {
    let one = |program: &str, args: &[&str], name: &str| (!name.is_empty()).then(|| admin(title, program, &[args, &[name]].concat()));
    match system.packages {
        Packages::Apt => {
            // libdvdcss may not be handed out ready made: its package builds it from VideoLAN's source, in a second step.
            let then = if apt == "libdvd-pkg" { " && dpkg-reconfigure -f noninteractive libdvd-pkg" } else { "" };
            Some(admin(title, "env", &["DEBIAN_FRONTEND=noninteractive", "sh", "-c", &format!("apt-get update && apt-get install -y {apt}{then}")]))
        }
        Packages::Pacman => one("pacman", &["-S", "--needed", "--noconfirm"], pacman),
        Packages::Dnf => one("dnf", &["install", "-y"], dnf),
        Packages::Zypper => one("zypper", &["--non-interactive", "install"], zypper),
        Packages::Unknown => None,
    }
}

fn winget(title: &'static str, id: &str) -> Command {
    command(title, "winget", &["install", "--id", id, "-e", "--source", "winget", "--accept-source-agreements", "--accept-package-agreements", "--disable-interactivity"])
}

fn by_package(system: &System, part: Part, title: &'static str, names: [&str; 4], brew: &str, win: &str) -> Option<Way> {
    let [apt, pacman, dnf, zypper] = names;
    let install = |from, one| Some(Way::Install { part, from, commands: vec![one], sign_in_again: false });
    match system.os {
        Os::Linux => install("your system's packages", package(system, title, apt, pacman, dnf, zypper)?),
        Os::Mac if !brew.is_empty() => install("Homebrew", command(title, system.brew.as_ref()?.to_str()?, &["install", brew])),
        Os::Windows if system.winget && !win.is_empty() => install("winget, Microsoft's package manager", winget(title, win)),
        _ => None,
    }
}

/// How a part gets onto this system.
pub fn way(part: Part, system: &System) -> Way {
    let page = |url, steps| Way::Page { part, url, steps };
    match part {
        Part::Ffmpeg => by_package(system, part, "Installing FFmpeg", ["ffmpeg", "ffmpeg", "ffmpeg-free", "ffmpeg"], "ffmpeg", "Gyan.FFmpeg")
            .unwrap_or(page("https://ffmpeg.org/download.html", "Download a build for your system and put ffmpeg and ffprobe next to Mr. Ripper.")),
        Part::DvdCss => by_package(system, part, "Installing libdvdcss", ["libdvd-pkg", "libdvdcss", "", ""], "libdvdcss", "")
            .unwrap_or(page("https://www.videolan.org/developers/libdvdcss.html", "Your system does not offer it ready made. MakeMKV reads protected DVDs too, for free.")),
        Part::Java => by_package(
            system,
            part,
            "Installing Java",
            ["default-jre-headless", "jre-openjdk-headless", "java-latest-openjdk-headless", "java-21-openjdk-headless"],
            "",
            "EclipseAdoptium.Temurin.21.JRE",
        )
        .unwrap_or(page("https://www.makemkv.com/bdjava/", "The page explains which Java MakeMKV looks for on your system.")),
        Part::MakeMkv => match system.os {
            Os::Linux => {
                let mut commands = Vec::new();
                if !system.flatpak {
                    let Some(flatpak) = package(system, "Installing Flatpak", "flatpak", "flatpak", "flatpak", "flatpak") else {
                        return page(MAKEMKV_LINUX_PAGE, "The page has the source code and the steps to build it.");
                    };
                    commands.push(flatpak);
                }
                commands.push(command("Adding Flathub", "flatpak", &["remote-add", "--user", "--if-not-exists", "flathub", FLATHUB]));
                commands.push(command("Downloading MakeMKV", "flatpak", &["install", "--user", "--noninteractive", "-y", "--or-update", "flathub", MAKEMKV_FLATPAK]));
                Way::Install { part, from: "Flathub", commands, sign_in_again: false }
            }
            Os::Windows if system.winget => Way::Install {
                part,
                from: "winget, Microsoft's package manager",
                commands: vec![winget("Installing MakeMKV", "GuinpinSoft.MakeMKV")],
                sign_in_again: false,
            },
            Os::Windows => page(MAKEMKV_PAGE, "Download MakeMKV for Windows and run the installer. This page goes on by itself when it is done."),
            Os::Mac => page(
                MAKEMKV_PAGE,
                "Download MakeMKV for Mac and drag it to Applications. macOS will not open it at first: go to System Settings, Privacy & Security, and press Open Anyway. This page goes on by itself when it is done.",
            ),
        },
        Part::DriveDriver => Way::Install {
            part,
            from: "your system",
            commands: vec![admin("Loading the driver", "sh", &["-c", "modprobe sg && echo sg > /etc/modules-load.d/sg.conf"])],
            sign_in_again: false,
        },
        Part::DriveAccess => match drive_group() {
            Some((user, group)) => Way::Install { part, from: "your system", commands: vec![admin("Adding you to the group", "usermod", &["-aG", &group, &user])], sign_in_again: true },
            None => page("https://wiki.archlinux.org/title/Optical_disc_drive", "Give your user access to the drive's device file."),
        },
    }
}

/// How the installed MakeMKV gets to its newest version.
pub fn update_makemkv(system: &System, tool: &Tool) -> Way {
    if system.os == Os::Linux && tool.before.is_empty() {
        return Way::Page { part: Part::MakeMkv, url: MAKEMKV_LINUX_PAGE, steps: "It was built from source on this computer, so the new version has to be built too. The page has the steps." };
    }
    way(Part::MakeMkv, system)
}

/// What to install for something a disc needs. Licence matters have no part: they need a key.
pub fn parts(need: Need, system: &System) -> Vec<Part> {
    match need {
        Need::DvdReader if matches!(way(Part::DvdCss, system), Way::Install { .. }) => vec![Part::DvdCss],
        Need::DvdReader | Need::MakeMkv | Need::MakeMkvTooOld => vec![Part::MakeMkv],
        Need::Java => vec![Part::Java],
        Need::DriveDriver => vec![Part::DriveDriver],
        Need::DriveAccess => vec![Part::DriveAccess],
        Need::TrialNotStarted | Need::TrialOver | Need::KeyExpired | Need::Drive4k => Vec::new(),
    }
}

pub fn has(part: Part, tools: &Tools) -> bool {
    match part {
        Part::Ffmpeg => tools.ffmpeg.is_some() && tools.ffprobe.is_some(),
        Part::DvdCss => tools.libdvdcss,
        Part::MakeMkv => tools.makemkvcon.is_some(),
        Part::Java | Part::DriveDriver | Part::DriveAccess => false,
    }
}

/// How a command gets the administrator's rights.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Elevate {
    /// The desktop's own password window.
    Desktop,
    /// In a terminal.
    Sudo,
}

/// Runs the commands of a [`Way::Install`] one after another.
pub fn install(commands: &[Command], elevate: Elevate, step: &mut dyn FnMut(&'static str), line: &(dyn Fn(&str) + Sync), cancel: &CancelToken) -> Result<()> {
    for command in commands {
        cancel.check()?;
        step(command.title);
        line(&format!("$ {command}"));
        let mut args: Vec<OsString> = command.args.iter().map(OsString::from).collect();
        let program = match (command.admin, elevate) {
            (false, _) => command.program.as_str(),
            (true, by) => {
                args.insert(0, command.program.as_str().into());
                if by == Elevate::Desktop { "pkexec" } else { "sudo" }
            }
        };
        let path = find_executable(None, &[program, &format!("{program}.exe")], &well_known_bin_dirs()).unwrap_or_else(|| program.into());
        let output = run_streaming(&path, &args, cancel, None, |l| line(l), |l| line(l))?;
        if output.status.success() || already_done(command, output.status.code()) {
            continue;
        }
        return Err(Error::other(match (command.admin, output.status.code()) {
            (true, Some(126)) => "The password window was closed, so nothing was installed.".to_owned(),
            (true, Some(127)) => "The system did not give permission. Run the command in a terminal instead.".to_owned(),
            _ => format!("{} did not work.", command.title),
        }));
    }
    Ok(())
}

/// winget counts "there is nothing newer" as a failure.
fn already_done(command: &Command, code: Option<i32>) -> bool {
    const NO_UPDATE: i32 = 0x8A15_002B_u32 as i32;
    command.program == "winget" && code == Some(NO_UPDATE)
}

/// Hands MakeMKV the user's key; MakeMKV itself checks and stores it.
pub fn register(tool: &Tool, key: &str) -> Result<()> {
    let key = key.trim();
    if key.is_empty() || key.starts_with('-') || key.contains(char::is_whitespace) {
        return Err(Error::other("That does not look like a MakeMKV key"));
    }
    let output = crate::tools::run_capture(&tool.path, &tool.args(&["reg", key]), &CancelToken::new(), Some(std::time::Duration::from_secs(20)))?;
    if output.status.success() {
        return Ok(());
    }
    let said = output.stdout.iter().chain(&output.stderr_tail).map(|l| l.trim()).rfind(|l| !l.is_empty()).unwrap_or_default();
    Err(Error::other(if said.contains("not found or invalid") { "MakeMKV does not accept this key. Check that all of it was copied." } else if said.is_empty() { "MakeMKV did not save the key" } else { said }))
}

/// Whether the system stands in the way of using a drive.
#[cfg(target_os = "linux")]
pub fn drive_need(path: &str) -> Option<Need> {
    let error = std::fs::File::open(path).err()?;
    (error.kind() == std::io::ErrorKind::PermissionDenied).then_some(Need::DriveAccess)
}
#[cfg(not(target_os = "linux"))]
pub fn drive_need(_path: &str) -> Option<Need> {
    None
}

/// MakeMKV talks to a drive through its generic device, which some distributions do not make.
pub fn lacks_driver(path: &str) -> bool {
    let block = Path::new("/sys/class/block").join(path.trim_start_matches("/dev/"));
    cfg!(target_os = "linux") && path.starts_with("/dev/sr") && block.exists() && !block.join("device/scsi_generic").exists()
}

/// The user, and the group that drives belong to.
#[cfg(target_os = "linux")]
fn drive_group() -> Option<(String, String)> {
    use std::os::unix::fs::MetadataExt;
    let user = std::env::var("USER").ok()?;
    let drive = mrr_device::list_drives().ok()?.into_iter().next()?;
    let id = std::fs::metadata(&drive.path).ok()?.gid();
    let groups = std::fs::read_to_string("/etc/group").ok()?;
    // Root's group would give away far more than a drive.
    let group = groups.lines().find_map(|line| {
        let mut fields = line.split(':');
        let name = fields.next()?;
        (id != 0 && fields.nth(1)?.parse() == Ok(id)).then(|| name.to_owned())
    })?;
    let plain = |name: &str| !name.starts_with('-') && name.chars().all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c));
    (plain(&user) && plain(&group)).then_some((user, group))
}
#[cfg(not(target_os = "linux"))]
fn drive_group() -> Option<(String, String)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn system(os: Os, packages: Packages) -> System {
        System { os, packages, flatpak: false, brew: None, winget: false }
    }

    fn shown(way: &Way) -> Vec<String> {
        match way {
            Way::Install { commands, .. } => commands.iter().map(Command::to_string).collect(),
            Way::Page { url, .. } => vec![(*url).to_owned()],
        }
    }

    #[test]
    fn makemkv_comes_from_its_official_place() {
        let ubuntu = system(Os::Linux, Packages::Apt);
        let commands = shown(&way(Part::MakeMkv, &ubuntu));
        assert_eq!(commands.len(), 3);
        assert_eq!(commands[0], "sudo env DEBIAN_FRONTEND=noninteractive sh -c 'apt-get update && apt-get install -y flatpak'");
        assert!(commands[2].starts_with("flatpak install --user") && commands[2].ends_with("flathub com.makemkv.MakeMKV"));
        // Nothing of it needs an administrator once Flatpak is there.
        let Way::Install { commands, .. } = way(Part::MakeMkv, &System { flatpak: true, ..ubuntu }) else { panic!() };
        assert!(commands.iter().all(|c| !c.admin));
        assert_eq!(shown(&way(Part::MakeMkv, &system(Os::Linux, Packages::Unknown))), [MAKEMKV_LINUX_PAGE]);
        assert_eq!(shown(&way(Part::MakeMkv, &system(Os::Mac, Packages::Unknown))), [MAKEMKV_PAGE]);
        assert_eq!(shown(&way(Part::MakeMkv, &system(Os::Windows, Packages::Unknown))), [MAKEMKV_PAGE]);
        let windows = System { winget: true, ..system(Os::Windows, Packages::Unknown) };
        assert!(shown(&way(Part::MakeMkv, &windows))[0].starts_with("winget install --id GuinpinSoft.MakeMKV -e"));
    }

    #[test]
    fn protected_dvds_use_whatever_the_system_offers() {
        assert_eq!(parts(Need::DvdReader, &system(Os::Linux, Packages::Apt)), [Part::DvdCss]);
        assert_eq!(parts(Need::DvdReader, &system(Os::Linux, Packages::Pacman)), [Part::DvdCss]);
        // Neither Fedora's own packages nor winget have libdvdcss.
        assert_eq!(parts(Need::DvdReader, &system(Os::Linux, Packages::Dnf)), [Part::MakeMkv]);
        assert_eq!(parts(Need::DvdReader, &System { winget: true, ..system(Os::Windows, Packages::Unknown) }), [Part::MakeMkv]);
        assert_eq!(parts(Need::DvdReader, &System { brew: Some("/opt/homebrew/bin/brew".into()), ..system(Os::Mac, Packages::Unknown) }), [Part::DvdCss]);
        assert_eq!(parts(Need::DvdReader, &system(Os::Mac, Packages::Unknown)), [Part::MakeMkv]);
        assert!(parts(Need::TrialOver, &system(Os::Linux, Packages::Apt)).is_empty());
    }

    #[test]
    fn a_built_makemkv_is_not_updated_through_flatpak() {
        let ubuntu = system(Os::Linux, Packages::Apt);
        assert_eq!(shown(&update_makemkv(&ubuntu, &Tool::new("/usr/bin/makemkvcon", ""))), [MAKEMKV_LINUX_PAGE]);
        let sandboxed = Tool { before: vec!["run".into()], ..Tool::new("/usr/bin/flatpak", "") };
        assert!(shown(&update_makemkv(&ubuntu, &sandboxed)).last().is_some_and(|c| c.contains("--or-update")));
    }

    #[cfg(unix)]
    #[test]
    fn a_failing_step_stops_the_rest() {
        let commands = [command("One", "sh", &["-c", "echo first; echo second >&2"]), command("Two", "sh", &["-c", "exit 3"]), command("Three", "sh", &["-c", "echo never"])];
        let lines = std::sync::Mutex::new(Vec::new());
        let mut steps = Vec::new();
        let result = install(&commands, Elevate::Desktop, &mut |s| steps.push(s), &|l| lines.lock().unwrap().push(l.to_owned()), &CancelToken::new());
        assert_eq!(result.unwrap_err().to_string(), "Two did not work.");
        assert_eq!(steps, ["One", "Two"]);
        let lines = lines.into_inner().unwrap();
        assert!(lines.iter().any(|l| l == "first") && lines.iter().any(|l| l == "second") && !lines.iter().any(|l| l == "never"));
    }

    #[test]
    fn keys_that_cannot_be_keys_are_not_passed_on() {
        let nowhere = Tool::new("/does/not/exist", "");
        for bad in ["", "  ", "--help", "two words"] {
            assert!(register(&nowhere, bad).unwrap_err().to_string().contains("does not look like"));
        }
    }
}
